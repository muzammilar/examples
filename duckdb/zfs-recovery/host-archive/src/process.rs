//! Bounded CLI supervision with a reserved group leader until descendant fencing.
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::OpenOptionsExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
const CAP: u64 = 64 * 1024 * 1024;
static SIGNALS: AtomicUsize = AtomicUsize::new(0);
static FENCE_FAILED: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupt(_: libc::c_int) {
    SIGNALS.fetch_add(1, Ordering::Relaxed);
}
pub fn fencing_failed() -> bool {
    FENCE_FAILED.load(Ordering::Relaxed)
}
pub fn interrupted() -> bool {
    SIGNALS.load(Ordering::Relaxed) != 0
}
pub fn install_signals() -> io::Result<()> {
    // WNOWAIT only reserves a leader while the OS retains its child status.
    let mut child_action: libc::sigaction = unsafe { std::mem::zeroed() };
    if unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut child_action) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if child_action.sa_sigaction != libc::SIG_DFL || child_action.sa_flags & libc::SA_NOCLDWAIT != 0
    {
        return Err(io::Error::other(
            "Host archive requires default SIGCHLD child reservation",
        ));
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = interrupt as *const () as usize;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
struct ChildGroup {
    child: Child,
    reaped: bool,
    cleanup_attempted: bool,
}
impl ChildGroup {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
            cleanup_attempted: false,
        }
    }

    fn exited(&self) -> io::Result<bool> {
        // Keep the leader waitable so its PID/process-group ID cannot be reused
        // before descendants have been fenced, even when the leader exits first.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        loop {
            let status = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.child.id() as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if status == 0 {
                return Ok(unsafe { info.si_pid() } != 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn no_live_group(&self) -> io::Result<bool> {
        let leader = self.child.id();
        #[cfg(target_os = "macos")]
        {
            let mut pids = [0 as libc::pid_t; 1024];
            let count = unsafe {
                libc::proc_listpgrppids(
                    leader as libc::pid_t,
                    pids.as_mut_ptr().cast(),
                    std::mem::size_of_val(&pids) as libc::c_int,
                )
            };
            if count <= 0 || count as usize >= pids.len() {
                return Err(io::Error::other(
                    "Cannot establish complete owned group membership",
                ));
            }
            for &pid in &pids[..count as usize] {
                if pid == leader as libc::pid_t {
                    continue;
                }
                let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
                let size = unsafe {
                    libc::proc_pidinfo(
                        pid,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        (&mut info as *mut libc::proc_bsdinfo).cast(),
                        std::mem::size_of_val(&info) as libc::c_int,
                    )
                };
                if size == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                if size != std::mem::size_of_val(&info) as libc::c_int {
                    return Err(io::Error::other("Cannot observe owned group member"));
                }
                if info.pbi_pgid == leader && info.pbi_status != libc::SZOMB {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        #[cfg(target_os = "linux")]
        {
            for entry in std::fs::read_dir("/proc")? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.is_empty()
                    || !name.bytes().all(|c| c.is_ascii_digit())
                    || name == leader.to_string()
                {
                    continue;
                }
                let raw = match std::fs::read_to_string(entry.path().join("stat")) {
                    Ok(v) => v,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let (_, rest) = raw
                    .rsplit_once(") ")
                    .ok_or_else(|| io::Error::other("Invalid kernel group observation"))?;
                let fields: Vec<_> = rest.split_whitespace().take(3).collect();
                if fields.len() != 3 {
                    return Err(io::Error::other("Incomplete kernel group observation"));
                }
                let group = fields[2].parse::<u32>().map_err(io::Error::other)?;
                if group == leader && fields[0] != "Z" && fields[0] != "X" {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Err(io::Error::other(
                "Unsupported process-group observation platform",
            ))
        }
    }

    fn finish(&mut self) -> io::Result<ExitStatus> {
        self.cleanup_attempted = true;
        let result = (|| {
            let exited = self.exited()?;
            let status = unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let failure = (status != 0)
                .then(io::Error::last_os_error)
                .filter(|error| error.raw_os_error() != Some(libc::ESRCH));
            #[cfg(target_os = "macos")]
            let failure = failure.filter(|error| {
                error.raw_os_error() != Some(libc::EPERM)
                    || !(exited && self.no_live_group().ok() == Some(true))
            });
            self.reap(exited, failure, Child::kill)
        })();
        if result.is_err() {
            FENCE_FAILED.store(true, Ordering::Relaxed);
        }
        result
    }

    fn reap(
        &mut self,
        mut exited: bool,
        failure: Option<io::Error>,
        kill_leader: fn(&mut Child) -> io::Result<()>,
    ) -> io::Result<ExitStatus> {
        if !exited
            && let Err(error) = kill_leader(&mut self.child)
            && self.exited().ok() != Some(true)
        {
            return Err(io::Error::other(format!(
                "group signal: {}; owned leader signal failed: {error}",
                failure
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "accepted".into())
            )));
        }
        let start = Instant::now();
        while !exited || !self.no_live_group()? {
            exited = self.exited()?;
            if !exited || !self.no_live_group()? {
                if start.elapsed() >= Duration::from_secs(1) {
                    return Err(io::Error::other(
                        "Native command group stop could not be proven within the cleanup deadline",
                    ));
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        // waitid established an exited, unreaped leader; this wait cannot block
        // on a live process, including when both permission checks failed.
        let waited = self.child.wait();
        self.reaped = waited.is_ok();
        if let Some(error) = failure {
            return Err(error);
        }
        waited
    }
}
impl Drop for ChildGroup {
    fn drop(&mut self) {
        if !self.reaped && !self.cleanup_attempted {
            let _ = self.finish();
        }
    }
}
fn nonblocking(pipe: &(impl AsRawFd + ?Sized)) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn drain(pipe: &mut (impl Read + ?Sized), file: &mut File, count: &mut u64) -> io::Result<bool> {
    let mut bytes = [0; 8192];
    for _ in 0..8 {
        match pipe.read(&mut bytes) {
            Ok(0) => return Ok(true),
            Ok(size) => {
                let retained = (CAP - *count).min(size as u64) as usize;
                file.write_all(&bytes[..retained])?;
                *count += retained as u64;
                if retained < size {
                    return Err(io::Error::other("Oversized native command output"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

trait ReadFd: Read + AsRawFd {}
impl<T: Read + AsRawFd> ReadFd for T {}

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: i32,
}
pub fn execute(
    argv: &[String],
    env: &std::collections::BTreeMap<String, String>,
    input: &[u8],
    directory: &Path,
    timeout: Duration,
    cleanup: bool,
    merged: bool,
) -> io::Result<Output> {
    if FENCE_FAILED.load(Ordering::Relaxed) {
        return Err(io::Error::other(
            "Previous command group fencing failed; no later CLI allowed",
        ));
    }
    if interrupted() && !cleanup {
        return Err(io::Error::other("Archive controller interrupted"));
    }
    std::fs::create_dir(directory)?;
    let fresh = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(name))
    };
    let mut stdin = fresh("stdin")?;
    stdin.write_all(input)?;
    stdin.sync_all()?;
    drop(stdin);
    let mut stdout = fresh("stdout")?;
    let mut stderr = fresh("stderr")?;
    let mut invocation = fresh("invocation.json")?;
    serde_json::to_writer(
        &mut invocation,
        &json!({"argv":argv,"timeout_ms":timeout.as_millis()}),
    )?;
    invocation.write_all(b"\n")?;
    invocation.sync_all()?;
    File::open(directory)?.sync_all()?;
    let (reader, writer) = io::pipe()?;
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .envs(env)
        .stdin(File::open(directory.join("stdin"))?)
        .process_group(0);
    if merged {
        command.stdout(writer.try_clone()?).stderr(writer);
    } else {
        drop(writer);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let mut group = ChildGroup::new(command.spawn()?);
    drop(command); // Release parent copies of the merged pipe writers.
    let mut out: Box<dyn ReadFd> = if merged {
        Box::new(reader)
    } else {
        Box::new(group.child.stdout.take().unwrap())
    };
    let mut err: Option<Box<dyn ReadFd>> = group
        .child
        .stderr
        .take()
        .map(|p| Box::new(p) as Box<dyn ReadFd>);
    nonblocking(&*out)?;
    if let Some(err) = &err {
        nonblocking(&**err)?;
    }
    let signal = SIGNALS.load(Ordering::Relaxed);
    let start = Instant::now();
    let (mut out_count, mut err_count) = (0, 0);
    let observed = (|| -> io::Result<()> {
        loop {
            drain(&mut *out, &mut stdout, &mut out_count)?;
            if let Some(err) = &mut err {
                drain(&mut **err, &mut stderr, &mut err_count)?;
            }
            if SIGNALS.load(Ordering::Relaxed) != signal {
                return Err(io::Error::other("Archive command interrupted"));
            }
            if group.exited()? {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Archive command deadline exceeded; mutation outcome ambiguous",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    // Fence on success/error/timeout before draining and sealing command evidence.
    let status = group.finish();
    let tail = (|| -> io::Result<()> {
        let started = Instant::now();
        loop {
            let stdout_closed = drain(&mut *out, &mut stdout, &mut out_count)?;
            let stderr_closed = match &mut err {
                Some(err) => drain(&mut **err, &mut stderr, &mut err_count)?,
                None => true,
            };
            if stdout_closed && stderr_closed {
                return Ok(());
            }
            if started.elapsed() > Duration::from_secs(2) {
                return Err(io::Error::other(
                    "Command capture writers remain after group stop",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    stdout.sync_all()?;
    stderr.sync_all()?;
    let status = match status {
        Ok(status) => status,
        Err(cleanup) => {
            return Err(match observed {
                Err(original) => io::Error::new(
                    original.kind(),
                    format!("{original}; group fencing also failed: {cleanup}"),
                ),
                Ok(()) => cleanup,
            });
        }
    };
    if let Err(error) = tail {
        FENCE_FAILED.store(true, Ordering::Relaxed);
        return Err(match observed {
            Err(original) => io::Error::new(
                original.kind(),
                format!("{original}; capture finalization also failed: {error}"),
            ),
            Ok(()) => error,
        });
    }
    let exit = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    let mut result = fresh("result.json")?;
    let record: Value = json!({"exit_code":exit,"timed_out":observed.as_ref().err().is_some_and(|e|e.kind()==io::ErrorKind::TimedOut),"interrupted":interrupted(),"error":observed.as_ref().err().map(ToString::to_string)});
    serde_json::to_writer(&mut result, &record)?;
    result.write_all(b"\n")?;
    result.sync_all()?;
    File::open(directory)?.sync_all()?;
    observed?;
    if interrupted() && !cleanup {
        return Err(io::Error::other(
            "Archive controller interrupted during command finalization",
        ));
    }
    let retained = |file: &mut File| -> io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        file.take(CAP + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > CAP {
            return Err(io::Error::other(
                "Command capture changed or exceeds retained bound",
            ));
        }
        Ok(bytes)
    };
    Ok(Output {
        stdout: retained(&mut stdout)?,
        stderr: retained(&mut stderr)?,
        exit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    fn environment() -> std::collections::BTreeMap<String, String> {
        [("PATH".into(), "/usr/bin:/bin".into())].into()
    }
    fn argv(script: &str, args: &[&str]) -> Vec<String> {
        let mut v = vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "archive-control".into(),
        ];
        v.extend(args.iter().map(|s| s.to_string()));
        v
    }
    fn stable(marker: &Path) {
        let before = std::fs::read(marker).unwrap();
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            std::fs::read(marker).unwrap(),
            before,
            "descendant heartbeat continued after command completion"
        );
    }
    #[test]
    fn leader_exit_fences_stubborn_descendant_before_capture_seal() {
        let _lock = LOCK.lock().unwrap();
        SIGNALS.store(0, Ordering::Relaxed);
        for code in ["0", "42"] {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("heartbeat");
            let script = "(exec 1>&- 2>&-; trap '' TERM; while :; do printf x >> \"$1\"; sleep 0.01; done) & while [ ! -s \"$1\" ]; do sleep 0.01; done; exit \"$2\"";
            let output = execute(
                &argv(script, &[marker.to_str().unwrap(), code]),
                &environment(),
                b"",
                &temp.path().join("command"),
                Duration::from_secs(2),
                false,
                false,
            )
            .unwrap();
            assert_eq!(output.exit, code.parse::<i32>().unwrap());
            stable(&marker);
        }
    }
    #[test]
    fn timeout_stops_group_and_continuous_output_still_observes_deadline() {
        let _lock = LOCK.lock().unwrap();
        SIGNALS.store(0, Ordering::Relaxed);
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("heartbeat");
        let script = "(trap '' TERM; while :; do printf x >> \"$1\"; sleep 0.01; done) & while :; do sleep 1; done";
        let error = execute(
            &argv(script, &[marker.to_str().unwrap()]),
            &environment(),
            b"",
            &temp.path().join("timeout"),
            Duration::from_millis(60),
            false,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        stable(&marker);
        let start = Instant::now();
        let error = execute(
            &["/usr/bin/yes".into(), "archive-flood".into()],
            &environment(),
            b"",
            &temp.path().join("flood"),
            Duration::from_millis(40),
            false,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn merged_log_preserves_stdout_stderr_order_and_separate_mode_is_exact() {
        let _lock = LOCK.lock().unwrap();
        SIGNALS.store(0, Ordering::Relaxed);
        let temp = tempfile::tempdir().unwrap();
        let args = argv("printf a;printf b >&2;printf c", &[]);
        let output = execute(
            &args,
            &environment(),
            b"",
            &temp.path().join("merged"),
            Duration::from_secs(2),
            false,
            true,
        )
        .unwrap();
        assert_eq!(output.stdout, b"abc");
        assert!(output.stderr.is_empty());
        let output = execute(
            &args,
            &environment(),
            b"",
            &temp.path().join("separate"),
            Duration::from_secs(2),
            false,
            false,
        )
        .unwrap();
        assert_eq!(output.stdout, b"ac");
        assert_eq!(output.stderr, b"b");
    }
    #[test]
    fn parent_signal_worker() {
        let Ok(marker) = std::env::var("DUCKLAB_SIGNAL_CONTROL_MARKER") else {
            return;
        };
        install_signals().unwrap();
        let marker = std::path::PathBuf::from(marker);
        let script = "printf '%s' $$ > \"$1.pid\"; (trap '' TERM; while :; do printf x >> \"$1\"; sleep 0.01; done) & while :; do sleep 1; done";
        let error = execute(
            &argv(script, &[marker.to_str().unwrap()]),
            &environment(),
            b"",
            &marker.with_extension("command"),
            Duration::from_secs(4),
            false,
            false,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("interrupted"));
        stable(&marker);
    }
    #[test]
    fn actual_parent_sigterm_cleans_up_owned_child_group() {
        let _lock = LOCK.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("heartbeat");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process::tests::parent_signal_worker",
                "--nocapture",
            ])
            .env("DUCKLAB_SIGNAL_CONTROL_MARKER", &marker)
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !marker.exists() {
            if start.elapsed() > Duration::from_secs(3) {
                let _ = child.kill();
                panic!("signal worker did not start")
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if start.elapsed() > Duration::from_secs(5) {
                let pid = std::fs::read_to_string(marker.with_extension("pid")).unwrap_or_default();
                if let Ok(pid) = pid.parse::<i32>() {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                let _ = child.kill();
                panic!("interrupted parent did not finish")
            }
            thread::sleep(Duration::from_millis(5));
        }
        stable(&marker);
    }
}
