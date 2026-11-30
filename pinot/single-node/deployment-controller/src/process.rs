use std::fs::{self, File, OpenOptions};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::Result;

pub struct Runner {
    pub captures: PathBuf,
    pub endpoint: Option<String>,
    pub directory: PathBuf,
    pub interrupted: Arc<AtomicBool>,
}

pub fn interruption_flag() -> Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, flag.clone())?;
    }
    Ok(flag)
}

impl Runner {
    pub fn check_interruption(&self) -> Result<()> {
        if self.interrupted.load(Ordering::Relaxed) {
            return Err("controller interrupted; no further native commands started".into());
        }
        Ok(())
    }

    pub fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Result<String> {
        self.check_interruption()?;
        crate::evidence::real_tree(&self.captures, true)?;
        fs::create_dir_all(&self.captures)?;
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let output = self
            .captures
            .join(format!("{}-{id}.stdout", std::process::id()));
        let error = output.with_extension("stderr");
        let create = |path: &PathBuf| OpenOptions::new().write(true).create_new(true).open(path);
        let mut command = Command::new(program);
        command.current_dir(&self.directory);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(create(&output)?)
            .stderr(create(&error)?);
        command.process_group(0);
        if let Some(endpoint) = &self.endpoint {
            command
                .env_remove("DOCKER_CONTEXT")
                .env("DOCKER_HOST", endpoint);
        }
        // Captures are ordinary files: a verbose child cannot deadlock on full
        // pipes or allocate unbounded controller memory while being supervised.
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn {program}: {error}"))?;
        let start = Instant::now();
        let status = loop {
            let exited = match exited_without_reaping(&child) {
                Ok(exited) => exited,
                Err(error) => {
                    fence_and_reap(&mut child)?;
                    return Err(error);
                }
            };
            if exited {
                // Keep the leader PID reserved until its whole group is fenced;
                // try_wait() would reap it and permit an unrelated PID reuse.
                break fence_and_reap(&mut child)?;
            }
            let interrupted = self.interrupted.load(Ordering::Relaxed);
            if interrupted || start.elapsed() >= timeout {
                // The Compose CLI may launch a plugin child. Kill the owned
                // process group, rather than leaving it to mutate the lab later.
                fence_and_reap(&mut child)?;
                return Err(format!(
                    "{program} {}; captures: {}; daemon-side mutations remain ambiguous",
                    if interrupted {
                        "interrupted".into()
                    } else {
                        format!("exceeded {timeout:?}")
                    },
                    output.display()
                )
                .into());
            }
            thread::sleep(Duration::from_millis(20));
        };
        if !status.success() {
            return Err(
                format!("{program} exited {status}; captures: {}", output.display()).into(),
            );
        }
        // All queried native responses are small. Oversized responses remain on
        // disk for diagnosis instead of being loaded into memory.
        if fs::metadata(&output)?.len() > 8 * 1024 * 1024 {
            return Err(format!("native response exceeds 8 MiB: {}", output.display()).into());
        }
        let text = fs::read_to_string(&output)?;
        fs::remove_file(output)?;
        fs::remove_file(error)?;
        Ok(text.trim().to_owned())
    }
}

fn exited_without_reaping(child: &Child) -> Result<bool> {
    // waitid writes a siginfo_t and WNOWAIT preserves our unreaped child's PID.
    // The zero initialization also identifies WNOHANG's no-status case.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if result == -1 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(format!("waitid for owned child: {error}").into());
    }
    Ok(info.si_signo == libc::SIGCHLD)
}

fn fence_and_reap(child: &mut Child) -> Result<ExitStatus> {
    // Command::process_group(0) made this child the owned group's leader. It has
    // not been reaped, so this negative PID cannot identify a recycled group.
    if unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) } == -1 {
        let error = std::io::Error::last_os_error();
        let empty_darwin_group = error.raw_os_error() == Some(libc::EPERM)
            && exited_without_reaping(child)?
            && group_has_no_live_members(child.id() as i32)?;
        if error.raw_os_error() != Some(libc::ESRCH) && !empty_darwin_group {
            return Err(format!("fence owned process group: {error}").into());
        }
    }
    Ok(child.wait()?)
}

#[cfg(not(target_os = "macos"))]
fn group_has_no_live_members(_leader: i32) -> Result<bool> {
    Ok(false)
}

#[cfg(target_os = "macos")]
fn group_has_no_live_members(leader: i32) -> Result<bool> {
    // XNU killpg1 skips SZOMB and returns EPERM for a zombie-only group. Do not
    // treat arbitrary EPERM as success: positively check the bounded native
    // group inventory while WNOWAIT still reserves its leader PID.
    // https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sig.c
    let mut pids = [0i32; 1024];
    unsafe {
        *libc::__error() = 0;
    }
    let count = unsafe {
        libc::proc_listpgrppids(
            leader,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as i32,
        )
    };
    if count < 0 || count as usize >= pids.len() {
        return Ok(false);
    }
    if count == 0 && std::io::Error::last_os_error().raw_os_error() != Some(0) {
        return Ok(false);
    }
    for &pid in &pids[..count as usize] {
        if pid == leader {
            continue;
        } // already proven exited with WNOWAIT
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let bytes = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                std::mem::size_of_val(&info) as i32,
            )
        };
        if bytes == 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            continue;
        }
        if bytes as usize != std::mem::size_of_val(&info) {
            return Ok(false);
        }
        if info.pbi_pgid == leader as u32 && info.pbi_status != libc::SZOMB {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn lock(path: &std::path::Path) -> Result<File> {
    crate::evidence::real_tree(path, true)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.try_lock()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> PathBuf {
        static NEXT_DIRECTORY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-controller-{}-{id}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn process_timeout_retains_evidence_and_lock_releases() {
        let dir = directory();
        let runner = Runner {
            captures: dir.clone(),
            endpoint: None,
            directory: std::env::temp_dir().canonicalize().unwrap(),
            interrupted: Arc::new(AtomicBool::new(false)),
        };
        let failure = runner.run(
            "sh",
            &["-c", "printf started; sleep 30"],
            Duration::from_millis(100),
        );
        assert!(failure.unwrap_err().to_string().contains("exceeded"));
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .any(|e| fs::read_to_string(e.unwrap().path()).unwrap() == "started")
        );
        let held = lock(&dir.join("lock")).unwrap();
        assert!(lock(&dir.join("lock")).is_err());
        drop(held);
        assert!(lock(&dir.join("lock")).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn successful_cli_cannot_leave_a_background_writer() {
        let dir = directory();
        let runner = Runner {
            captures: dir.join("captures"),
            endpoint: None,
            directory: std::env::temp_dir().canonicalize().unwrap(),
            interrupted: Arc::new(AtomicBool::new(false)),
        };
        let escaped = dir.join("escaped");
        runner
            .run(
                "sh",
                &[
                    "-c",
                    "(sleep 0.2; printf escaped > \"$1\") & exit 0",
                    "background",
                    escaped.to_str().unwrap(),
                ],
                Duration::from_secs(2),
            )
            .unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(!escaped.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "subprocess helper invoked by the signal regression"]
    fn signal_helper() {
        let Ok(directory) = std::env::var("PINOT_SIGNAL_TEST_DIRECTORY") else {
            return;
        };
        let directory = PathBuf::from(directory);
        let _lock = lock(&directory.join("lock")).unwrap();
        let runner = Runner {
            captures: directory.join("captures"),
            endpoint: None,
            directory: directory.clone(),
            interrupted: interruption_flag().unwrap(),
        };
        let result = runner.run("sh", &["-c", "i=0; while [ \"$i\" -lt 100 ]; do printf x >> \"$1\"; i=$((i+1)); sleep 0.03; done", "writer", directory.join("writes").to_str().unwrap()], Duration::from_secs(10));
        assert!(result.unwrap_err().to_string().contains("interrupted"));
    }

    #[test]
    fn termination_reaps_native_writer_before_releasing_controller_lock() {
        let dir = directory();
        fs::create_dir(&dir).unwrap();
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "process::tests::signal_helper"])
            .env("PINOT_SIGNAL_TEST_DIRECTORY", &dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join("writes").exists() {
            if Instant::now() > deadline {
                helper.kill().unwrap();
                helper.wait().unwrap();
                panic!("native writer did not start");
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(lock(&dir.join("lock")).is_err());
        unsafe {
            libc::kill(helper.id() as i32, libc::SIGTERM);
        }
        loop {
            if let Some(status) = helper.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() > deadline {
                helper.kill().unwrap();
                helper.wait().unwrap();
                panic!("interrupted controller did not terminate");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let bytes = fs::metadata(dir.join("writes")).unwrap().len();
        thread::sleep(Duration::from_millis(150));
        assert_eq!(fs::metadata(dir.join("writes")).unwrap().len(), bytes);
        assert!(lock(&dir.join("lock")).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
