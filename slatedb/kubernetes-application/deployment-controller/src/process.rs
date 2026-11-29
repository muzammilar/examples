use crate::evidence::{directory, read, seal, unique};
use anyhow::{bail, ensure, Context, Result};
use nix::{
    libc,
    sys::signal::{killpg, Signal},
    unistd::Pid,
};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Native {
    pub root: PathBuf,
    pub env: BTreeMap<String, String>,
    pub interrupted: Arc<AtomicBool>,
}
pub struct Output {
    pub code: i32,
    pub out: String,
    pub err: String,
}
impl Native {
    pub fn new(root: PathBuf) -> Result<Self> {
        let mut env = std::env::vars()
            .filter(|(k, _)| {
                !k.starts_with("AWS_")
                    && !["DOCKER_HOST", "DOCKER_CONTEXT", "KUBECONFIG", "KUBECTL"]
                        .contains(&k.as_str())
            })
            .collect::<BTreeMap<_, _>>();
        env.insert("AWS_CONFIG_FILE".into(), "/dev/null".into());
        env.insert("AWS_SHARED_CREDENTIALS_FILE".into(), "/dev/null".into());
        env.insert("AWS_EC2_METADATA_DISABLED".into(), "true".into());
        Ok(Self {
            root,
            env,
            interrupted: Arc::new(AtomicBool::new(false)),
        })
    }
    pub fn observe_signals(&self) -> Result<()> {
        for signal in [libc::SIGINT, libc::SIGTERM] {
            signal_hook::flag::register(signal, self.interrupted.clone())?;
        }
        Ok(())
    }
    pub fn output(&self, args: &[&str], input: &str, timeout: Duration) -> Result<Output> {
        ensure!(
            !args.is_empty() && !self.interrupted.load(Ordering::Relaxed),
            "Controller interrupted; no new command may start"
        );
        let dir = self.root.join("results/process-evidence");
        directory(&dir)?;
        let base = dir.join(unique());
        let out = base.with_extension("stdout");
        let err = base.with_extension("stderr");
        let stdin = base.with_extension("stdin");
        seal(&stdin, input.as_bytes())?;
        let create = |p: &std::path::Path| -> Result<File> {
            Ok(OpenOptions::new().write(true).create_new(true).open(p)?)
        };
        let mut command = Command::new(args[0]);
        command
            .args(&args[1..])
            .current_dir(&self.root)
            .env_clear()
            .envs(&self.env)
            .process_group(0)
            .stdin(File::open(&stdin)?)
            .stdout(Stdio::from(create(&out)?))
            .stderr(Stdio::from(create(&err)?));
        let child = command
            .spawn()
            .with_context(|| format!("Start {}", args[0]))?;
        let mut child = OwnedChild::new(child);
        let pid = child.pid;
        let began = Instant::now();
        let mut failure = None;
        loop {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            let code = unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.child.id(),
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if code < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                failure = Some(format!("Cannot observe owned command: {error}"));
                break;
            }
            if unsafe { info.assume_init() }.si_signo == libc::SIGCHLD {
                break;
            }
            if self.interrupted.load(Ordering::Relaxed) || began.elapsed() >= timeout {
                failure = Some(
                    "Native command interrupted/timed out; daemon effects remain ambiguous".into(),
                );
                break;
            }
            if out.metadata()?.len() > 16 * 1024 * 1024 || err.metadata()?.len() > 16 * 1024 * 1024
            {
                failure = Some("Native command exceeded capture limit".into());
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // waitid(WNOWAIT) reserves the leader PID until its remaining process group is fenced.
        let fenced = killpg(pid, Signal::SIGKILL);
        let status = child.reap()?;
        if let Err(error) = fenced {
            ensure!(
                error == nix::errno::Errno::ESRCH
                    || (error == nix::errno::Errno::EPERM && no_live_group(pid)),
                "Cannot fence owned native command group: {error}"
            );
        }
        if let Some(error) = failure {
            bail!("{error}; captures {}", base.display())
        }
        ensure!(
            out.metadata()?.len() <= 16 * 1024 * 1024 && err.metadata()?.len() <= 16 * 1024 * 1024,
            "Capture limit exceeded"
        );
        Ok(Output {
            code: status.code().unwrap_or(
                128 + std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0),
            ),
            out: String::from_utf8(read(&out)?)?,
            err: String::from_utf8(read(&err)?)?,
        })
    }
    pub fn run(&self, args: &[&str], input: &str, timeout: u64) -> Result<String> {
        let value = self.output(args, input, Duration::from_secs(timeout))?;
        ensure!(
            value.code == 0,
            "Native command failed {}: {}\n{}",
            value.code,
            value.err,
            value.out
        );
        Ok(value.out.trim_end_matches(['\r', '\n']).to_owned())
    }
}

struct OwnedChild {
    child: std::process::Child,
    pid: Pid,
    active: bool,
}
impl OwnedChild {
    fn new(child: std::process::Child) -> Self {
        let pid = Pid::from_raw(child.id() as i32);
        Self {
            child,
            pid,
            active: true,
        }
    }
    fn reap(&mut self) -> Result<std::process::ExitStatus> {
        let status = self.child.wait()?;
        self.active = false;
        Ok(status)
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.active {
            let _ = killpg(self.pid, Signal::SIGKILL);
            let _ = self.child.wait();
        }
    }
}

#[cfg(target_os = "macos")]
fn no_live_group(pid: Pid) -> bool {
    let mut pids = [0i32; 1024];
    unsafe {
        *libc::__error() = 0;
    }
    let count = unsafe {
        libc::proc_listpgrppids(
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
        if *member == pid.as_raw() {
            continue;
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = unsafe {
            libc::proc_pidinfo(
                *member,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<libc::proc_bsdinfo>() as i32,
            )
        };
        if size == 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            continue;
        }
        if size as usize != std::mem::size_of::<libc::proc_bsdinfo>() {
            return false;
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pgid == pid.as_raw() as u32 && info.pbi_status != libc::SZOMB {
            return false;
        }
    }
    true
}
#[cfg(not(target_os = "macos"))]
fn no_live_group(_: Pid) -> bool {
    false
}
