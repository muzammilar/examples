use crate::Result;
use nix::{
    libc,
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    io,
    path::PathBuf,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

pub const PROJECT: &str = "ozone-single-node";
pub const IMAGE: &str =
    "apache/ozone:2.2.2@sha256:7e1a0aeb319c834078f65a45ace78e78d2b39a298705a8659f65a83c6dc16998";
pub const ROLES: [&str; 5] = ["init-storage", "scm", "om", "datanode", "gateway"];
static TERMINATED: AtomicBool = AtomicBool::new(false);

pub fn observe_termination() -> Result<()> {
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        TERMINATED.store(true, Ordering::SeqCst);
    });
    Ok(())
}

pub struct Engine {
    pub root: PathBuf,
    pub project: String,
    pub workload_image: String,
    endpoint: String,
    uid: String,
}

impl Engine {
    pub async fn local(root: PathBuf) -> Result<Self> {
        if root.join("results/pending-tool.json").exists() {
            return Err("An interrupted tool has ambiguous daemon-side effects; inspect its pending receipt, native task and journals before manual reconciliation".into());
        }
        let uid = std::env::var("LAB_UID").map_err(|_| "LAB_UID is required; use Make")?;
        uid.parse::<u32>()?;
        let output = execute(
            Command::new("docker").current_dir(&root).args([
                "context",
                "inspect",
                "--format",
                "{{(index .Endpoints \"docker\").Host}}",
            ]),
            Duration::from_secs(15),
        )
        .await?;
        let endpoint = successful(output, "inspect local Docker endpoint")?;
        if !endpoint.starts_with("unix://") {
            return Err("Local Unix Docker endpoint required".into());
        }
        Ok(Self {
            project: project_name(&root),
            workload_image: format!("{}-workload:local", project_name(&root)),
            root,
            endpoint,
            uid,
        })
    }

    pub async fn docker(&self, args: &[&str], limit: Duration) -> Result<Output> {
        let mut command = Command::new("docker");
        command
            .current_dir(&self.root)
            .args(args)
            .env_remove("DOCKER_CONTEXT")
            .env("DOCKER_HOST", &self.endpoint)
            .env("LAB_UID", &self.uid)
            .env("LAB_WORKLOAD_IMAGE", &self.workload_image)
            .env("AWS_CONFIG_FILE", "/dev/null")
            .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
            .env("AWS_EC2_METADATA_DISABLED", "true");
        for name in [
            "AWS_PROFILE",
            "AWS_DEFAULT_PROFILE",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
        ] {
            command.env_remove(name);
        }
        execute(&mut command, limit).await
    }

    pub async fn compose_output(&self, args: &[&str]) -> Result<Output> {
        let mut full = vec![
            "compose",
            "--env-file",
            "/dev/null",
            "--project-name",
            &self.project,
            "--file",
            "compose.yaml",
        ];
        full.extend_from_slice(args);
        let limit = if args.first() == Some(&"build") {
            900
        } else {
            90
        };
        self.docker(&full, Duration::from_secs(limit)).await
    }

    pub async fn compose(&self, args: &[&str]) -> Result<String> {
        successful(
            self.compose_output(args).await?,
            &format!("compose {args:?}"),
        )
    }

    pub async fn admin(&self, args: &[&str]) -> Result<String> {
        let mut command = vec!["ozone"];
        command.extend_from_slice(args);
        self.tool("admin", &command).await
    }

    async fn tool(&self, role: &str, args: &[&str]) -> Result<String> {
        let name = format!("{}-{role}-task", self.project);
        let receipt = self.root.join("results/pending-tool.json");
        if receipt.exists() {
            return Err(
                "A tool invocation remains ambiguous; do not retry it automatically".into(),
            );
        }
        crate::state::write_json_once(
            &receipt,
            &serde_json::json!({"name":name,"role":role,"args":args}),
        )?;
        let mut full = vec!["run", "--rm", "--no-deps", "--name", &name, role];
        full.extend_from_slice(args);
        let output = self.compose_output(&full).await?;
        let remaining = successful(
            self.docker(
                &[
                    "container",
                    "ls",
                    "--all",
                    "--filter",
                    &format!("name=^{name}$"),
                    "--quiet",
                ],
                Duration::from_secs(30),
            )
            .await?,
            "verify task removal",
        )?;
        if !remaining.is_empty() {
            return Err("Tool task still exists; preserve ambiguous pending receipt".into());
        }
        std::fs::remove_file(&receipt)?;
        std::fs::File::open(receipt.parent().ok_or("Missing tool receipt directory")?)?
            .sync_all()?;
        successful(output, &format!("{role} {args:?}"))
    }

    pub async fn workload(&self, args: &[&str]) -> Result<String> {
        self.tool("workload", args).await
    }
}

fn project_name(root: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let digest = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    format!("{PROJECT}-{}", &digest[..12])
}

async fn execute(command: &mut Command, limit: Duration) -> Result<Output> {
    // Let the persistent observer record a signal received between commands.
    tokio::task::yield_now().await;
    if TERMINATED.load(Ordering::SeqCst) {
        return Err(
            "Controller termination requested; no further native command will start".into(),
        );
    }
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut exits = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child())?;
    command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let evidence_root = command
        .as_std()
        .get_current_dir()
        .unwrap_or(std::path::Path::new("."))
        .join("results/process-evidence");
    let mut child = command.spawn()?;
    let group = Pid::from_raw(child.id().ok_or("Missing subprocess ID")?.try_into()?);
    let mut stdout = child.stdout.take().ok_or("Missing subprocess stdout")?;
    let mut stderr = child.stderr.take().ok_or("Missing subprocess stderr")?;
    let mut captured_stdout = Vec::new();
    let mut captured_stderr = Vec::new();
    let collect = async {
        tokio::try_join!(
            observe_exit(group, &mut exits),
            bounded_output(&mut stdout, &mut captured_stdout),
            bounded_output(&mut stderr, &mut captured_stderr)
        )?;
        Ok::<_, io::Error>(())
    };
    let failure = tokio::select! {
        biased;
        _ = interrupt.recv() => Some("Controller received SIGINT".to_owned()),
        _ = terminate.recv() => Some("Controller received SIGTERM".to_owned()),
        outcome = timeout(limit, collect) => match outcome {
            Ok(Ok(())) => match live_descendants(group) {
                Ok(false) => None,
                Ok(true) => Some("A descendant outlived the native CLI".to_owned()),
                Err(error) => Some(format!("Could not observe the completed CLI's process group: {error}")),
            },
            Ok(Err(error)) => Some(format!("Subprocess capture failed: {error}")),
            Err(_) => Some(format!("Command exceeded {}s", limit.as_secs_f64())),
        },
    };
    // Keep the unreaped leader's identity reserved through the group fence.
    let stopped = timeout(Duration::from_secs(2), async {
        fence_group(group).await?;
        child.wait().await
    })
    .await;
    let failure = match (failure, stopped) {
        (None, Ok(Ok(status))) => {
            return Ok(Output {
                status,
                stdout: captured_stdout,
                stderr: captured_stderr,
            });
        }
        (Some(error), Ok(Ok(_))) => format!("{error}; owned group stopped and leader reaped"),
        (error, stopped) => format!(
            "{}; group stop/reap={stopped:?}",
            error.as_deref().unwrap_or("Native process fencing failed")
        ),
    };
    std::fs::create_dir_all(&evidence_root)?;
    let prefix = evidence_root.join(crate::state::unique_name()?);
    std::fs::write(prefix.with_extension("stdout"), captured_stdout)?;
    std::fs::write(prefix.with_extension("stderr"), captured_stderr)?;
    Err(format!(
        "{failure}; mutating effects remain ambiguous; captures: {}",
        prefix.display()
    )
    .into())
}

async fn observe_exit(group: Pid, exits: &mut tokio::signal::unix::Signal) -> io::Result<()> {
    while !exited_without_reaping(group)? {
        exits
            .recv()
            .await
            .ok_or_else(|| io::Error::other("SIGCHLD observer closed"))?;
    }
    Ok(())
}

fn exited_without_reaping(group: Pid) -> io::Result<bool> {
    // nix 0.30 does not expose waitid on macOS. WNOWAIT retains the owned
    // child's PID, and zeroed siginfo covers a WNOHANG check with no exit.
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                group.as_raw() as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(unsafe { info.assume_init().si_pid() } == group.as_raw());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

async fn fence_group(group: Pid) -> io::Result<()> {
    exited_without_reaping(group)?; // Reject ECHILD before signaling a group.
    match killpg(group, Signal::SIGKILL) {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
        // Darwin returns EPERM for a group containing only zombies.
        Err(nix::errno::Errno::EPERM)
            if exited_without_reaping(group)? && !live_descendants(group)? => {}
        Err(error) => return Err(error.into()),
    }
    while !exited_without_reaping(group)? || live_descendants(group)? {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn live_descendants(group: Pid) -> io::Result<bool> {
    let mut pids = [0i32; 1024];
    let count = unsafe {
        *libc::__error() = 0;
        libc::proc_listpgrppids(
            group.as_raw(),
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as i32,
        )
    };
    if !(0..1024).contains(&count)
        || (count == 0 && io::Error::last_os_error().raw_os_error() != Some(0))
    {
        return Err(io::Error::other("Cannot enumerate the owned process group"));
    }
    for &pid in &pids[..count as usize] {
        if pid == group.as_raw() {
            continue;
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = unsafe {
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<libc::proc_bsdinfo>() as i32,
            )
        };
        if size == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            continue;
        }
        if size as usize != std::mem::size_of::<libc::proc_bsdinfo>() {
            return Err(io::Error::other("Cannot observe process group member"));
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pgid == group.as_raw() as u32 && info.pbi_status != libc::SZOMB {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn live_descendants(group: Pid) -> io::Result<bool> {
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid == group.as_raw() {
            continue;
        }
        let stat = match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if linux_stat_member_is_live(&stat, group)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(any(target_os = "linux", test))]
fn linux_stat_member_is_live(stat: &[u8], group: Pid) -> io::Result<bool> {
    // The parenthesized command name may contain spaces, ')' or non-UTF-8 bytes.
    let stat = String::from_utf8_lossy(stat);
    let mut fields = stat
        .rsplit_once(") ")
        .ok_or_else(|| io::Error::other("Invalid process stat"))?
        .1
        .split_whitespace();
    let state = fields
        .next()
        .ok_or_else(|| io::Error::other("Missing process state"))?;
    let member_group = fields
        .nth(1)
        .and_then(|value| value.parse::<i32>().ok())
        .ok_or_else(|| io::Error::other("Missing process group"))?;
    if member_group != group.as_raw() {
        return Ok(false);
    }
    match state {
        "Z" => {
            // num_threads (field 20) is 15 fields after pgrp (field 5).
            // A zombie thread-group leader can still have live sibling threads.
            let threads = fields
                .nth(14)
                .and_then(|value| value.parse::<u32>().ok())
                .ok_or_else(|| io::Error::other("Missing process thread count"))?;
            Ok(threads > 1)
        }
        "X" => Ok(false),
        _ => Ok(true),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn live_descendants(_: Pid) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Process group observation requires Linux or macOS",
    ))
}

async fn bounded_output(
    reader: &mut (impl AsyncRead + Unpin),
    bytes: &mut Vec<u8>,
) -> std::io::Result<()> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        if bytes.len() + count > MAX_BYTES {
            return Err(std::io::Error::other("Subprocess output exceeded 4 MiB"));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

pub fn successful(output: Output, action: &str) -> Result<String> {
    if !output.status.success() {
        return Err(format!(
            "{action}: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_namespaces_are_stable_and_distinct() {
        let first = std::path::Path::new("/repository/checkout-a/ozone/single-node");
        let second = std::path::Path::new("/repository/checkout-b/ozone/single-node");
        assert_eq!(project_name(first), project_name(first));
        assert_ne!(project_name(first), project_name(second));
    }

    #[test]
    fn linux_zombie_leader_can_still_have_live_threads() -> Result<()> {
        let group = Pid::from_raw(44);
        let fields = ["0"; 14].join(" "); // Fields 6 through 19.
        let member = |state, group, threads| {
            format!("124 (plugin) name) {state} 1 {group} {fields} {threads} 0 0")
        };
        assert!(!linux_stat_member_is_live(
            member("Z", 44, 1).as_bytes(),
            group
        )?);
        assert!(linux_stat_member_is_live(
            member("Z", 44, 2).as_bytes(),
            group
        )?);
        assert!(linux_stat_member_is_live(
            member("S", 44, 1).as_bytes(),
            group
        )?);
        assert!(!linux_stat_member_is_live(
            member("Z", 45, 2).as_bytes(),
            group
        )?);
        assert!(linux_stat_member_is_live(b"124 (plugin) Z 1 44", group).is_err());
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn capture_preserves_both_streams_and_exit_failure() -> Result<()> {
        let output = execute(
            Command::new("sh").args(["-c", "printf out; printf err >&2; exit 7"]),
            Duration::from_secs(2),
        )
        .await?;
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        assert!(successful(output, "fixture").is_err());
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exited_leader_is_still_waitable_through_group_fence() -> Result<()> {
        let mut exits = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child())?;
        let mut child = Command::new("sh")
            .args(["-c", "exit 7"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = Pid::from_raw(child.id().ok_or("Missing fixture process ID")?.try_into()?);
        timeout(Duration::from_secs(2), observe_exit(group, &mut exits)).await??;
        assert!(exited_without_reaping(group)?);
        timeout(Duration::from_secs(2), fence_group(group)).await??;
        assert!(exited_without_reaping(group)?);
        assert_eq!(child.wait().await?.code(), Some(7));
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stalled_or_unbounded_children_are_rejected() -> Result<()> {
        let directory = crate::state::test_directory("subprocess")?;
        let started = tokio::time::Instant::now();
        assert!(
            execute(
                Command::new("sleep").arg("30").current_dir(&directory),
                Duration::from_millis(25)
            )
            .await
            .is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            execute(
                Command::new("yes").current_dir(&directory),
                Duration::from_secs(2)
            )
            .await
            .is_err()
        );
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn timeout_kills_plugin_descendants_and_preserves_partial_output() -> Result<()> {
        let directory = crate::state::test_directory("descendant")?;
        // The parent exits, but its plugin keeps the capture pipes open. The
        // timeout must still fence the whole group with the leader reserved.
        let mut fixture = Command::new("sh");
        fixture
            .current_dir(&directory)
            .args(["-c", "printf started; (sleep 1; touch escaped) & exit 0"]);
        assert!(
            execute(&mut fixture, Duration::from_millis(50))
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(!directory.join("escaped").exists());
        let captures = std::fs::read_dir(directory.join("results/process-evidence"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        assert!(
            captures
                .iter()
                .any(|path| std::fs::read(path).is_ok_and(|bytes| bytes == b"started"))
        );
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn detached_output_does_not_allow_a_descendant_to_escape_cli_exit() -> Result<()> {
        for status in ["0", "7"] {
            let directory = crate::state::test_directory("detached-descendant")?;
            let mut fixture = Command::new("sh");
            fixture.current_dir(&directory).args([
                "-c", "printf parent; (sleep 0.2; touch escaped) >/dev/null 2>&1 < /dev/null & exit \"$1\"", "fixture", status,
            ]);
            let result = execute(&mut fixture, Duration::from_secs(2)).await;
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("descendant outlived")
            );
            tokio::time::sleep(Duration::from_millis(350)).await;
            assert!(!directory.join("escaped").exists());
            std::fs::remove_dir_all(directory)?;
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn termination_kills_descendants_before_controller_exit() -> Result<()> {
        for signal in [Signal::SIGINT, Signal::SIGTERM] {
            let directory = crate::state::test_directory("signal")?;
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "command::tests::termination_child_fixture",
                    "--ignored",
                ])
                .env("CONTROLLER_SIGNAL_FIXTURE", &directory)
                .kill_on_drop(true)
                .spawn()?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while !directory.join("ready").exists() {
                if tokio::time::Instant::now() > deadline {
                    return Err("Signal fixture did not start".into());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            nix::sys::signal::kill(
                Pid::from_raw(child.id().ok_or("Missing fixture process ID")?.try_into()?),
                signal,
            )?;
            assert!(
                tokio::time::timeout(Duration::from_secs(3), child.wait())
                    .await??
                    .success()
            );
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(!directory.join("escaped").exists());
            assert!(directory.join("cancelled").exists());
            std::fs::remove_dir_all(directory)?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture, invoked only by termination regression"]
    fn termination_child_fixture() -> Result<()> {
        let directory = PathBuf::from(std::env::var("CONTROLLER_SIGNAL_FIXTURE")?);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                observe_termination()?;
                let mut command = Command::new("sh");
                command
                    .current_dir(&directory)
                    .args(["-c", "touch ready; (sleep 1; touch escaped) & wait"]);
                assert!(
                    execute(&mut command, Duration::from_secs(30))
                        .await
                        .is_err()
                );
                std::fs::write(directory.join("cancelled"), "process group reaped")?;
                Ok(())
            })
    }
}
