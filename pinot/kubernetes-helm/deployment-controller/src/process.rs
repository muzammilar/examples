//! Bounded native processes: owned groups are fenced before the OS lock drops.
use crate::{Result, state};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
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
}
impl Runner {
    pub fn new(root: PathBuf) -> Result<Self> {
        let flag = Arc::new(AtomicBool::new(false));
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            signal_hook::flag::register(signal, flag.clone())?;
        }
        Ok(Self {
            root,
            terminated: flag,
        })
    }
    #[cfg(test)]
    pub(crate) fn request_termination(&self) {
        self.terminated.store(true, Ordering::Relaxed);
    }
    pub fn check(&self) -> Result<()> {
        if self.terminated.load(Ordering::Relaxed) {
            Err("Controller interrupted; native task effects may remain ambiguous".into())
        } else {
            Ok(())
        }
    }
    pub fn run(&self, command: &mut Command, seconds: u64) -> Result<Output> {
        self.execute(command, seconds, false, None)
    }
    pub(crate) fn run_input(
        &self,
        command: &mut Command,
        seconds: u64,
        input: &Path,
    ) -> Result<Output> {
        self.execute(command, seconds, false, Some(input))
    }
    /// Only fault restoration uses this path. The already-recorded interruption
    /// remains the action's failure; restoration is bounded independently.
    pub(crate) fn run_recovery(&self, command: &mut Command, seconds: u64) -> Result<Output> {
        self.execute(command, seconds, true, None)
    }
    fn execute(
        &self,
        command: &mut Command,
        seconds: u64,
        recovery: bool,
        input: Option<&Path>,
    ) -> Result<Output> {
        if !recovery {
            self.check()?;
        }
        let dir = self.root.join("results/process-evidence");
        state::real_tree(&dir, true)?;
        fs::create_dir_all(&dir)?;
        let prefix = dir.join(state::unique_name()?);
        let out = prefix.with_extension("stdout");
        let err = prefix.with_extension("stderr");
        let stdout = OpenOptions::new().write(true).create_new(true).open(&out)?;
        let stderr = OpenOptions::new().write(true).create_new(true).open(&err)?;
        let stdin = if let Some(path) = input {
            state::regular(path)?;
            Stdio::from(fs::File::open(path)?)
        } else {
            Stdio::null()
        };
        let child = command
            .current_dir(&self.root)
            .process_group(0)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()?;
        let mut owned = OwnedGroup::new(child)?;
        let until = Instant::now() + Duration::from_secs(seconds);
        let outcome = (|| -> Result<()> {
            loop {
                if !recovery {
                    self.check()?;
                }
                capture_size(&out, &err)?;
                if exited_without_reaping(owned.group)? {
                    return Ok(());
                }
                if Instant::now() >= until {
                    return Err(format!("Native deadline exceeded {seconds}s").into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })();
        // WNOWAIT reserves the leader PID/PGID until this fence is complete.
        // Thus a recycled process-group identity can never receive our signal.
        let status = owned.fence_and_reap()?;
        outcome.map_err(|e| format!("{e}; captures {}", prefix.display()))?;
        capture_size(&out, &err)?;
        let mut ob = Vec::new();
        let mut eb = Vec::new();
        fs::File::open(&out)?
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut ob)?;
        fs::File::open(&err)?
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut eb)?;
        if ob.len() as u64 > MAX_OUTPUT || eb.len() as u64 > MAX_OUTPUT {
            return Err("Final native capture exceeded 8 MiB per stream".into());
        }
        Ok(Output {
            status,
            stdout: ob,
            stderr: eb,
        })
    }
}
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
fn capture_size(out: &Path, err: &Path) -> Result<()> {
    if fs::metadata(out)?.len() > MAX_OUTPUT || fs::metadata(err)?.len() > MAX_OUTPUT {
        return Err("Native output exceeded 8 MiB per stream".into());
    }
    Ok(())
}
struct OwnedGroup {
    child: Child,
    group: Pid,
    reaped: bool,
}
impl OwnedGroup {
    fn new(mut child: Child) -> Result<Self> {
        match i32::try_from(child.id()) {
            Ok(id) => Ok(Self {
                child,
                group: Pid::from_raw(id),
                reaped: false,
            }),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e.into())
            }
        }
    }
    fn fence_and_reap(&mut self) -> Result<std::process::ExitStatus> {
        match killpg(self.group, Signal::SIGKILL) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
            Err(nix::errno::Errno::EPERM) if no_live_group(self.group) => {}
            Err(e) => return Err(e.into()),
        }
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }
}
impl Drop for OwnedGroup {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = killpg(self.group, Signal::SIGKILL);
            let _ = self.child.kill();
            let _ = self.child.wait();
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
pub fn namespace(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    format!(
        "pinot-helm-{}",
        &format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()))[..12]
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captures_and_bounds() -> Result<()> {
        let root = state::test_directory("process")?;
        let r = Runner::new(root.clone())?;
        let o = r.run(
            Command::new("sh").args(["-c", "printf out;printf err >&2;exit 7"]),
            2,
        )?;
        assert_eq!(o.stdout, b"out");
        assert_eq!(o.stderr, b"err");
        assert!(!o.status.success());
        assert!(
            r.run(Command::new("sh").args(["-c", "sleep 10"]), 0)
                .is_err()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn namespaces_distinct() {
        assert_ne!(namespace(Path::new("/a")), namespace(Path::new("/b")));
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;
    #[test]
    fn helper() -> Result<()> {
        if let Some(root) = std::env::var_os("PINOT_CONTROLLER_SIGNAL_FIXTURE") {
            let root = PathBuf::from(root);
            let r = Runner::new(root)?;
            assert!(
                r.run(
                    Command::new("sh")
                        .args(["-c", "touch child-started; (sleep 1; touch escaped) & wait"]),
                    20
                )
                .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn interruption_fences_group_before_controller_exit() -> Result<()> {
        let root = state::test_directory("signal")?;
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "process::signal_tests::helper", "--nocapture"])
            .env("PINOT_CONTROLLER_SIGNAL_FIXTURE", &root)
            .spawn()?;
        let until = Instant::now() + Duration::from_secs(5);
        while !root.join("child-started").exists() {
            if child.try_wait()?.is_some() {
                return Err("Signal fixture exited before child started".into());
            }
            if Instant::now() > until {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Signal fixture readiness deadline".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        nix::sys::signal::kill(Pid::from_raw(child.id().try_into()?), Signal::SIGTERM)?;
        assert!(child.wait()?.success());
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!root.join("escaped").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn successful_parent_cannot_leave_a_background_descendant() -> Result<()> {
        let root = state::test_directory("descendant")?;
        let r = Runner::new(root.clone())?;
        assert!(
            r.run(
                Command::new("sh")
                    .args(["-c", "(sleep 1; touch escaped) >/dev/null 2>&1 & exit 0"]),
                2
            )
            .is_ok_and(|o| o.status.success())
        );
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!root.join("escaped").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    #[test]
    fn exited_child_stays_reserved_until_group_fence() -> Result<()> {
        let child = Command::new("sh")
            .args(["-c", "exit 7"])
            .process_group(0)
            .spawn()?;
        let mut owned = OwnedGroup::new(child)?;
        let until = Instant::now() + Duration::from_secs(2);
        while !exited_without_reaping(owned.group)? {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(exited_without_reaping(owned.group)?);
        let status = owned.fence_and_reap()?;
        assert_eq!(status.code(), Some(7));
        Ok(())
    }
    #[test]
    fn fast_exiting_oversized_output_is_rejected() -> Result<()> {
        let root = state::test_directory("output-cap")?;
        let runner = Runner::new(root.clone())?;
        assert!(
            runner
                .run(
                    Command::new("sh")
                        .args(["-c", "dd if=/dev/zero bs=1048576 count=9 2>/dev/null"]),
                    3
                )
                .is_err()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

// Darwin may return EPERM for a group containing only zombie members.
// A successful native membership/status observation is required before accepting
// that result; unknown/truncated observations and any live member fail closed.
#[cfg(target_os = "macos")]
fn no_live_group(pid: Pid) -> bool {
    let mut pids = [0i32; 1024];
    unsafe {
        *nix::libc::__error() = 0;
    }
    let count = unsafe {
        nix::libc::proc_listpgrppids(
            pid.as_raw(),
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as i32,
        )
    };
    if !(0..1024).contains(&count)
        || (count == 0 && std::io::Error::last_os_error().raw_os_error() != Some(0))
    {
        return false;
    }
    for member in pids.iter().take(count as usize) {
        let mut info = std::mem::MaybeUninit::<nix::libc::proc_bsdinfo>::zeroed();
        let size = unsafe {
            nix::libc::proc_pidinfo(
                *member,
                nix::libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<nix::libc::proc_bsdinfo>() as i32,
            )
        };
        if size == 0 && std::io::Error::last_os_error().raw_os_error() == Some(nix::libc::ESRCH) {
            continue;
        }
        if size as usize != std::mem::size_of::<nix::libc::proc_bsdinfo>() {
            return false;
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pgid == pid.as_raw() as u32 && info.pbi_status != nix::libc::SZOMB {
            return false;
        }
    }
    true
}
#[cfg(not(target_os = "macos"))]
fn no_live_group(_: Pid) -> bool {
    false
}

#[cfg(test)]
mod capture_failure_tests {
    use super::*;
    #[test]
    fn capture_error_still_fences_owned_children() -> Result<()> {
        let root = state::test_directory("capture-error")?;
        let runner = Runner::new(root.clone())?;
        let outcome=runner.run(Command::new("sh").args(["-c","printf started >&2; rm results/process-evidence/*.stdout; (sleep 1; touch escaped) & wait"]),5);
        assert!(outcome.is_err());
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!root.join("escaped").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_live_membership_never_qualifies_zombie_only_exception() {
        assert!(!no_live_group(nix::unistd::getpgrp()));
    }
}

#[cfg(test)]
mod interruption_preflight_tests {
    use super::*;
    #[test]
    fn requested_interruption_starts_no_command() -> Result<()> {
        let root = state::test_directory("interruption-preflight")?;
        let runner = Runner::new(root.clone())?;
        runner.request_termination();
        assert!(
            runner
                .run(Command::new("sh").args(["-c", "touch should-not-exist"]), 1)
                .is_err()
        );
        assert!(!root.join("should-not-exist").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
