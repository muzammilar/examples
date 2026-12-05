//! Bounded native processes: owned groups are fenced before the OS lock drops.
use crate::{NativeResult as Result, state};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
#[derive(Clone)]
pub struct Runner {
    pub root: PathBuf,
    terminated: Arc<AtomicBool>,
    fence_failed: Arc<AtomicBool>,
}
impl Runner {
    pub fn new(root: PathBuf) -> Result<Self> {
        state::fence_guard(&root)?;
        // WNOWAIT reserves identities only when the OS retains child status.
        let mut disposition = std::mem::MaybeUninit::<nix::libc::sigaction>::zeroed();
        if unsafe {
            nix::libc::sigaction(
                nix::libc::SIGCHLD,
                std::ptr::null(),
                disposition.as_mut_ptr(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let disposition = unsafe { disposition.assume_init() };
        if disposition.sa_sigaction != nix::libc::SIG_DFL
            || disposition.sa_flags & nix::libc::SA_NOCLDWAIT != 0
        {
            return Err(
                "Supervisor requires default SIGCHLD disposition to reserve child identities"
                    .into(),
            );
        }
        let flag = Arc::new(AtomicBool::new(false));
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            signal_hook::flag::register(signal, flag.clone())?;
        }
        Ok(Self {
            root,
            terminated: flag,
            fence_failed: Arc::new(AtomicBool::new(false)),
        })
    }
    pub fn check(&self) -> Result<()> {
        self.check_fence()?;
        if self.terminated.load(Ordering::Relaxed) {
            Err("Controller interrupted; native task effects may remain ambiguous".into())
        } else {
            Ok(())
        }
    }
    fn check_fence(&self) -> Result<()> {
        if self.fence_failed.load(Ordering::Relaxed) {
            return Err("Native process fence remains unresolved; all commands refused".into());
        }
        state::fence_guard(&self.root)
    }
    pub fn run(&self, command: &mut Command, seconds: u64) -> Result<Output> {
        self.execute(command, seconds, false, None)
    }
    /// Only fault restoration uses this path. The already-recorded interruption
    /// remains the action's failure; restoration is bounded independently.
    pub fn run_recovery(&self, command: &mut Command, seconds: u64) -> Result<Output> {
        self.execute(command, seconds, true, None)
    }
    pub fn run_input(
        &self,
        command: &mut Command,
        seconds: u64,
        input: fs::File,
    ) -> Result<Output> {
        self.execute(command, seconds, false, Some(input))
    }
    fn execute(
        &self,
        command: &mut Command,
        seconds: u64,
        recovery: bool,
        input: Option<fs::File>,
    ) -> Result<Output> {
        self.check_fence()?;
        if !recovery {
            self.check()?;
        }
        let dir = self.root.join("results/process-evidence");
        state::real_tree(&dir, true)?;
        fs::create_dir_all(&dir)?;
        let prefix = dir.join(state::unique_name()?);
        let out = prefix.with_extension("stdout");
        let err = prefix.with_extension("stderr");
        let mut stdout = OpenOptions::new().write(true).create_new(true).open(&out)?;
        let mut stderr = OpenOptions::new().write(true).create_new(true).open(&err)?;
        let child = command
            .current_dir(&self.root)
            .process_group(0)
            .stdin(input.map_or_else(Stdio::null, Stdio::from))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut owned = OwnedGroup::new(child, self.root.clone(), self.fence_failed.clone())?;
        let mut op = owned.child.stdout.take().ok_or("Missing stdout pipe")?;
        let mut ep = owned.child.stderr.take().ok_or("Missing stderr pipe")?;
        nonblocking(&op)?;
        nonblocking(&ep)?;
        let until = Instant::now() + Duration::from_secs(seconds);
        let outcome = (|| -> Result<()> {
            loop {
                if !recovery {
                    self.check()?;
                }
                drain(&mut op, &mut stdout)?;
                drain(&mut ep, &mut stderr)?;
                if Instant::now() >= until {
                    return Err(format!("Native deadline exceeded {seconds}s").into());
                }
                if owned.observe()? {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        let status = match owned.fence_and_reap() {
            Ok(status) => status,
            Err(error) => {
                owned.poison(&error.to_string());
                return Err(error);
            }
        };
        let tail = (|| -> Result<()> {
            drain(&mut op, &mut stdout)?;
            drain(&mut ep, &mut stderr)?;
            Ok(())
        })();
        stdout.sync_all()?;
        stderr.sync_all()?;
        outcome.map_err(|e| format!("{e}; captures {}", prefix.display()))?;
        tail?;
        if !recovery {
            self.check()?;
        }
        Ok(Output {
            status,
            stdout: fs::read(out)?,
            stderr: fs::read(err)?,
        })
    }
}
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
fn nonblocking(fd: &impl std::os::fd::AsRawFd) -> Result<()> {
    let raw = fd.as_raw_fd();
    let flags = unsafe { nix::libc::fcntl(raw, nix::libc::F_GETFL) };
    if flags < 0
        || unsafe { nix::libc::fcntl(raw, nix::libc::F_SETFL, flags | nix::libc::O_NONBLOCK) } < 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn drain(input: &mut impl Read, output: &mut fs::File) -> Result<()> {
    use std::io::Write;
    let mut buffer = [0u8; 65536];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                let used = output.metadata()?.len();
                let keep = (MAX_OUTPUT.saturating_sub(used) as usize).min(count);
                output.write_all(&buffer[..keep])?;
                if keep < count {
                    return Err("Native output exceeded 8 MiB per stream".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
}
struct OwnedGroup {
    child: Child,
    group: Pid,
    reaped: bool,
    reserved: bool,
    root: PathBuf,
    fence_failed: Arc<AtomicBool>,
}
impl OwnedGroup {
    fn new(child: Child, root: PathBuf, fence_failed: Arc<AtomicBool>) -> Result<Self> {
        match i32::try_from(child.id()) {
            Ok(id) => Ok(Self {
                child,
                group: Pid::from_raw(id),
                reaped: false,
                reserved: true,
                root,
                fence_failed,
            }),
            Err(e) => {
                fence_failed.store(true, Ordering::Relaxed);
                let _ = state::retain_unresolved_fence(
                    &root,
                    0,
                    "Unrepresentable native child identity",
                );
                std::mem::forget(child);
                Err(e.into())
            }
        }
    }
    fn observe(&mut self) -> Result<bool> {
        match exited_without_reaping(self.group) {
            Ok(exited) => Ok(exited),
            Err(error) => {
                self.reserved = false;
                self.poison(&error.to_string());
                Err(error)
            }
        }
    }
    fn poison(&self, reason: &str) {
        self.fence_failed.store(true, Ordering::Relaxed);
        if let Err(error) = state::retain_unresolved_fence(&self.root, self.group.as_raw(), reason)
        {
            eprintln!("Cannot persist unresolved fence: {error}; {reason}");
        }
    }
    fn fence_and_reap(&mut self) -> Result<std::process::ExitStatus> {
        if !self.reserved {
            return Err("Native child reservation was lost; no signal authority remains".into());
        }
        self.observe()?;
        match killpg(self.group, Signal::SIGKILL) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
            Err(nix::errno::Errno::EPERM) if no_live_group(self.group) => {}
            Err(e) => return Err(e.into()),
        }
        let until = Instant::now() + Duration::from_secs(2);
        while !self.observe()? || !group_no_live_members(self.group)? {
            if Instant::now() >= until {
                return Err("Reserved child did not exit after fencing".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = match self.child.wait() {
            Ok(status) => status,
            Err(error) => {
                self.reserved = false;
                self.poison(&error.to_string());
                return Err(error.into());
            }
        };
        self.reaped = true;
        Ok(status)
    }
}
impl Drop for OwnedGroup {
    fn drop(&mut self) {
        if !self.reaped {
            if !self.reserved {
                self.poison("Owned child reservation was lost");
                return;
            }
            let _ = killpg(self.group, Signal::SIGKILL);
            let _ = self.child.kill();
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                match self.observe() {
                    Ok(true) if group_no_live_members(self.group).unwrap_or(false) => {
                        if let Err(error) = self.child.wait() {
                            self.poison(&format!("Final bounded reap failed: {error}"));
                        }
                        break;
                    }
                    Err(_) => break,
                    _ if Instant::now() >= until => {
                        self.poison("Bounded fallback could not prove owned group stopped");
                        eprintln!("Unable to fence reserved child {}", self.group);
                        break;
                    }
                    _ => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }
}
fn exited_without_reaping(pid: Pid) -> Result<bool> {
    // nix 0.30 exposes waitid only on Linux/BSD, whereas this lab also runs on
    // Darwin. This narrow libc call uses initialized siginfo storage, WNOWAIT
    // and our owned, unreaped child's PID; no process-global signal state changes.
    let mut info = std::mem::MaybeUninit::<nix::libc::siginfo_t>::zeroed();
    let result = unsafe {
        nix::libc::waitid(
            nix::libc::P_PID,
            pid.as_raw() as nix::libc::id_t,
            info.as_mut_ptr(),
            nix::libc::WEXITED | nix::libc::WNOHANG | nix::libc::WNOWAIT,
        )
    };
    if result != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(e.into());
    }
    // Successful waitid initialized this record; zero initialization also covers
    // platforms that leave siginfo unchanged when WNOHANG observes a live child.
    Ok(unsafe { info.assume_init().si_pid() } == pid.as_raw())
}
pub fn success(output: Output, action: &str) -> Result<String> {
    if !output.status.success() {
        return Err(format!(
            "{action}: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}
fn group_no_live_members(pid: Pid) -> std::io::Result<bool> {
    let leader = pid.as_raw() as u32;
    #[cfg(target_os = "macos")]
    {
        let mut pids = [0 as nix::libc::pid_t; 1024];
        let count = unsafe {
            nix::libc::proc_listpgrppids(
                leader as nix::libc::pid_t,
                pids.as_mut_ptr().cast(),
                std::mem::size_of_val(&pids) as nix::libc::c_int,
            )
        };
        if count <= 0 || count as usize >= pids.len() {
            return Err(std::io::Error::other(
                "Cannot establish complete owned group membership",
            ));
        }
        for &pid in &pids[..count as usize] {
            if pid == leader as nix::libc::pid_t {
                continue;
            }
            let mut info: nix::libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = unsafe {
                nix::libc::proc_pidinfo(
                    pid,
                    nix::libc::PROC_PIDTBSDINFO,
                    0,
                    (&mut info as *mut nix::libc::proc_bsdinfo).cast(),
                    std::mem::size_of_val(&info) as nix::libc::c_int,
                )
            };
            if size == 0 && std::io::Error::last_os_error().raw_os_error() == Some(nix::libc::ESRCH)
            {
                continue;
            }
            if size != std::mem::size_of_val(&info) as nix::libc::c_int {
                return Err(std::io::Error::other("Cannot observe owned group member"));
            }
            if info.pbi_pgid == leader && info.pbi_status != nix::libc::SZOMB {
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
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let (_, rest) = raw
                .rsplit_once(") ")
                .ok_or_else(|| std::io::Error::other("Invalid kernel group observation"))?;
            let fields: Vec<_> = rest.split_whitespace().take(3).collect();
            if fields.len() != 3 {
                return Err(std::io::Error::other("Incomplete kernel group observation"));
            }
            let group = fields[2].parse::<u32>().map_err(std::io::Error::other)?;
            if group == leader && fields[0] != "Z" && fields[0] != "X" {
                return Ok(false);
            }
        }
        Ok(true)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(std::io::Error::other(
            "Unsupported process-group observation platform",
        ))
    }
}

fn no_live_group(pid: Pid) -> bool {
    group_no_live_members(pid).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn directory() -> PathBuf {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(".build/controller-unit")
            .join(state::unique_name().unwrap());
        state::real_tree(&path, true).unwrap();
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn unresolved_fence_blocks_recovery_and_new_sessions() {
        let root = directory();
        fs::create_dir_all(root.join("results")).unwrap();
        let runner = Runner::new(root.clone()).unwrap();
        runner.fence_failed.store(true, Ordering::Relaxed);
        state::retain_unresolved_fence(&root, 123, "synthetic unresolved fence").unwrap();
        assert!(
            runner
                .run_recovery(
                    Command::new("/bin/sh").args(["-c", "touch must-not-run"]),
                    2
                )
                .is_err()
        );
        assert!(Runner::new(root.clone()).is_err());
        assert!(!root.join("must-not-run").exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn deadline_fences_descendants_and_preserves_captures() {
        let root = directory();
        let runner = Runner::new(root.clone()).unwrap();
        assert!(
            runner
                .run(
                    Command::new("/bin/sh")
                        .args(["-c", "printf witness; (sleep 1; touch escaped) & wait"]),
                    0
                )
                .is_err()
        );
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!root.join("escaped").exists());
        assert_eq!(
            fs::read_dir(root.join("results/process-evidence"))
                .unwrap()
                .count(),
            2
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn retained_stream_is_hard_capped() {
        let root = directory();
        let runner = Runner::new(root.clone()).unwrap();
        assert!(
            runner
                .run(
                    Command::new("/bin/sh")
                        .args(["-c", "dd if=/dev/zero bs=1048576 count=16 2>/dev/null"]),
                    5
                )
                .is_err()
        );
        for file in fs::read_dir(root.join("results/process-evidence")).unwrap() {
            assert!(file.unwrap().metadata().unwrap().len() <= MAX_OUTPUT);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn complete_nonzero_exit_is_not_success() {
        let root = directory();
        let runner = Runner::new(root.clone()).unwrap();
        let output = runner
            .run(
                Command::new("/bin/sh").args(["-c", "printf evidence;exit 7"]),
                3,
            )
            .unwrap();
        assert_eq!(output.stdout, b"evidence");
        assert_eq!(output.status.code(), Some(7));
        fs::remove_dir_all(root).unwrap();
    }
}
