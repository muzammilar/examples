//! Keep the command leader waitable until its process group is fenced.
// Same owned-command semantics as this example's platform-bootstrap supervisor.
use crate::invalid;
use std::{
    io,
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};
pub(crate) struct Workload {
    pub(crate) child: Child,
    reaped: bool,
    cleanup_attempted: bool,
}
impl Workload {
    pub(crate) fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
            cleanup_attempted: false,
        }
    }

    pub(crate) fn exited(&self) -> io::Result<bool> {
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

    #[cfg(target_os = "macos")]
    fn zombie_only_group(&self) -> bool {
        if self.exited().ok() != Some(true) {
            return false;
        }
        // Darwin killpg returns EPERM for a group containing only its zombie
        // leader. libproc's PROC_PGRP_ONLY query includes that waitable zombie.
        // Two slots distinguish exactly that leader from any other member;
        // errors, truncated/multiple entries or unfamiliar PIDs never authorize
        // ignoring a failed signal. The unreaped leader still reserves its ID.
        const PROC_PGRP_ONLY: u32 = 2; // macOS SDK sys/proc_info.h
        let mut members = [0 as libc::pid_t; 2];
        let bytes = unsafe {
            libc::proc_listpids(
                PROC_PGRP_ONLY,
                self.child.id(),
                members.as_mut_ptr().cast(),
                std::mem::size_of_val(&members) as libc::c_int,
            )
        };
        bytes == std::mem::size_of::<libc::pid_t>() as libc::c_int
            && members[0] == self.child.id() as libc::pid_t
    }

    pub(crate) fn finish(&mut self) -> io::Result<ExitStatus> {
        if self.reaped {
            return self.child.wait();
        }
        self.cleanup_attempted = true;
        (|| {
            let exited = self.exited()?;
            let status = unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let failure = (status != 0)
                .then(io::Error::last_os_error)
                .filter(|error| error.raw_os_error() != Some(libc::ESRCH));
            #[cfg(target_os = "macos")]
            let failure = failure.filter(|error| {
                error.raw_os_error() != Some(libc::EPERM) || !self.zombie_only_group()
            });
            self.reap(exited, failure, Child::kill)
        })()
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
            return Err(invalid(format!(
                "group signal: {}; owned leader signal failed: {error}",
                failure
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "accepted".into())
            )));
        }
        let start = Instant::now();
        while !exited {
            exited = self.exited()?;
            if !exited {
                if start.elapsed() >= Duration::from_secs(1) {
                    return Err(invalid(
                        "Native command leader did not exit within the cleanup deadline",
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
            return Err(invalid(format!(
                "Owned command process-group signal failed: {error}; effects remain ambiguous"
            )));
        }
        waited
    }
}
impl Drop for Workload {
    fn drop(&mut self) {
        if !self.reaped
            && !self.cleanup_attempted
            && let Err(error) = self.finish()
        {
            eprintln!("Observer cleanup failed: {error}");
            if let Err(failure) = crate::persist_failure(&error.to_string()) {
                eprintln!("Cannot persist observer cleanup failure: {failure}");
            }
        }
    }
}
