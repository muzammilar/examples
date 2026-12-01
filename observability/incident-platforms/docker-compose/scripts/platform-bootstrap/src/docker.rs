//! Example-owned Docker/Compose transport; registry credential discovery is disabled.
use crate::{
    invalid,
    workflow::{Output, Runtime},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
const CAP: u64 = 4 * 1024 * 1024;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static FENCE_FAILED: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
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
                error.raw_os_error() != Some(libc::EPERM) || !self.zombie_only_group()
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
fn nonblocking(pipe: &impl AsRawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn drain(pipe: &mut impl Read, file: &mut File, count: &mut u64) -> io::Result<()> {
    let mut bytes = [0; 8192];
    loop {
        match pipe.read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(size) => {
                let retained = (CAP - *count).min(size as u64) as usize;
                file.write_all(&bytes[..retained])?;
                *count += retained as u64;
                if retained < size {
                    return Err(invalid("Oversized native command output"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn unlinked(path: &Path, directory: bool) -> io::Result<()> {
    for part in path.ancestors() {
        if fs::symlink_metadata(part)?.file_type().is_symlink() {
            return Err(invalid("Linked native bootstrap path"));
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(invalid("Unexpected native bootstrap path type"));
    }
    Ok(())
}
fn read(path: &Path) -> io::Result<Vec<u8>> {
    unlinked(path, false)?;
    let mut body = Vec::new();
    File::open(path)?.take(CAP + 1).read_to_end(&mut body)?;
    if body.len() as u64 > CAP {
        return Err(invalid("Oversized native bootstrap file"));
    }
    Ok(body)
}
fn fresh(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}
fn directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => unlinked(path, true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            unlinked(path.parent().unwrap(), true)?;
            fs::create_dir(path)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}
fn pinned(image: &str) -> io::Result<()> {
    let digest = image.rsplit_once('@').map(|v| v.1).unwrap_or(image);
    if image.chars().any(char::is_whitespace)
        || digest.len() != 71
        || !digest.starts_with("sha256:")
        || !digest[7..]
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(invalid("Native platform images must be digest-pinned"));
    }
    Ok(())
}

pub struct Docker {
    root: PathBuf,
    pub destination: PathBuf,
    binary: PathBuf,
    endpoint: String,
    project: String,
    platform: &'static str,
    ingress: &'static str,
    uid: u32,
    manifest: Value,
    anonymous: PathBuf,
    started: Instant,
    sequence: usize,
    existing: Vec<Value>,
}
impl Docker {
    pub fn open(root: &Path, request: &Value, mode: &str) -> io::Result<Self> {
        if root.canonicalize()? != root
            || root.file_name().and_then(|s| s.to_str()) != Some("docker-compose")
        {
            return Err(invalid("Expected owned incident Compose directory"));
        }
        unlinked(root, true)?;
        unlinked(&root.join("compose.yaml"), false)?;
        let endpoint = request["endpoint"]
            .as_str()
            .filter(|s| s.starts_with("unix:///") && !s.contains(['\n', '\0']))
            .ok_or_else(|| invalid("Local Unix Docker endpoint required"))?
            .to_owned();
        let platform = match mode {
            "clickstack-bootstrap" => "clickstack",
            "signoz-bootstrap" => "signoz",
            _ => "grafana",
        };
        let ingress = match request["ingress_mode"].as_str().unwrap_or("native") {
            "native" => "native",
            "persistent-queue" if ["clickstack", "signoz"].contains(&platform) => {
                "persistent-queue"
            }
            _ => return Err(invalid("Unsupported bootstrap ingress mode")),
        };
        let expected_project = if ingress == "native" {
            "obs-incident-platforms".to_owned()
        } else {
            format!("obs-incident-platforms-{platform}-persistent-queue")
        };
        let project = request["project"]
            .as_str()
            .filter(|s| *s == expected_project)
            .ok_or_else(|| invalid("Unexpected native bootstrap project"))?
            .to_owned();
        let binary = PathBuf::from(
            request["docker"]
                .as_str()
                .ok_or_else(|| invalid("Missing Docker executable"))?,
        );
        if !binary.is_absolute() || !fs::metadata(&binary)?.is_file() {
            return Err(invalid("Expected installed Docker executable"));
        }
        let uid = request["uid"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| invalid("Invalid lab workload UID"))?;
        let attempt = request["attempt"]
            .as_str()
            .filter(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
            .ok_or_else(|| invalid("Invalid native attempt ID"))?;
        let bootstrap = mode.ends_with("bootstrap");
        let mut parent = root.join(if bootstrap { "results" } else { ".build" });
        directory(&parent)?;
        for part in if bootstrap {
            vec!["platforms", platform, "bootstrap"]
        } else {
            vec!["grafana-active"]
        } {
            parent = parent.join(part);
            directory(&parent)?;
        }
        let destination = parent.join(attempt);
        fs::create_dir(&destination)?;
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o700))?;
        let anonymous = destination.join("docker-config");
        fs::create_dir(&anonymous)?;
        // Docker retains normal Linux system-plugin lookup; expose only installed
        // Desktop/system plugin directories, never the user's credential config.
        let plugins: Vec<_> = [
            "/Applications/Docker.app/Contents/Resources/cli-plugins",
            "/usr/local/lib/docker/cli-plugins",
            "/usr/local/libexec/docker/cli-plugins",
            "/usr/lib/docker/cli-plugins",
            "/usr/libexec/docker/cli-plugins",
        ]
        .into_iter()
        .filter(|p| Path::new(p).is_dir())
        .collect();
        let mut config = fresh(&anonymous.join("config.json"))?;
        serde_json::to_writer(&mut config, &json!({"cliPluginsExtraDirs":plugins}))
            .map_err(io::Error::other)?;
        writeln!(config)?;
        config.sync_all()?;
        unsafe {
            libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, interrupt as *const () as libc::sighandler_t);
        }
        let mut driver = Self {
            root: root.into(),
            destination,
            binary,
            endpoint,
            project,
            platform,
            ingress,
            uid,
            manifest: request["sources"].clone(),
            anonymous,
            started: Instant::now(),
            sequence: 0,
            existing: Vec::new(),
        };
        driver.save("tooling.json",&json!({"compiled_source_sha256":env!("BOOTSTRAP_SOURCE_SHA256"),"endpoint":driver.endpoint,"project":driver.project,"scope":"Native role readiness only; source workload qualification remains separate"}))?;
        Ok(driver)
    }
    fn capture(&mut self, args: &[&str]) -> io::Result<Output> {
        self.capture_bounded(args, Duration::from_secs(660))
    }
    fn capture_bounded(&mut self, args: &[&str], limit: Duration) -> io::Result<Output> {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(invalid("Native bootstrap interrupted"));
        }
        if FENCE_FAILED.load(Ordering::Relaxed) {
            return Err(invalid("Prior native command group could not be fenced"));
        }
        self.sequence += 1;
        let prefix = format!("command-{:03}", self.sequence);
        let stdout = self.destination.join(format!("{prefix}.stdout"));
        let stderr = self.destination.join(format!("{prefix}.stderr"));
        let mut stdout_file = fresh(&stdout)?;
        let mut stderr_file = fresh(&stderr)?;
        let mut child = ChildGroup::new(
            Command::new(&self.binary)
                .arg("--config")
                .arg(&self.anonymous)
                .args(["--host", &self.endpoint])
                .args(args)
                .current_dir(&self.root)
                .env_clear()
                .env("LAB_UID", self.uid.to_string())
                .env("COMPOSE_PROJECT_NAME", &self.project)
                .env("PLATFORM", self.platform)
                .env("INGRESS_MODE", self.ingress)
                .env("GRAFANA_BOOTSTRAP_ROOT", &self.root)
                .env("PLATFORM_BOOTSTRAP_ROOT", &self.root)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let mut output = child.child.stdout.take().unwrap();
        let mut errors = child.child.stderr.take().unwrap();
        nonblocking(&output)?;
        nonblocking(&errors)?;
        let start = Instant::now();
        let (mut out_count, mut err_count) = (0, 0);
        let result = (|| {
            loop {
                if INTERRUPTED.load(Ordering::Relaxed) {
                    return Err(invalid("Native bootstrap interrupted"));
                }
                drain(&mut output, &mut stdout_file, &mut out_count)?;
                drain(&mut errors, &mut stderr_file, &mut err_count)?;
                if child.exited()? {
                    return Ok(());
                }
                if start.elapsed() >= limit {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Native command deadline exceeded",
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
        })();
        // Fence the original group on success, nonzero exit and every error,
        // then reap its still-reserved leader and collect remaining output.
        let fenced = child.finish();
        let result = match (result, fenced) {
            (Ok(()), status) => status,
            (Err(primary), Ok(_)) => Err(primary),
            (Err(primary), Err(cleanup)) => {
                Err(invalid(format!("{primary}; group fencing: {cleanup}")))
            }
        };
        drain(&mut output, &mut stdout_file, &mut out_count)?;
        drain(&mut errors, &mut stderr_file, &mut err_count)?;
        stdout_file.sync_all()?;
        stderr_file.sync_all()?;
        let status = result?;
        Ok(Output {
            exit: status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1)),
            stdout: String::from_utf8(read(&stdout)?).map_err(io::Error::other)?,
            stderr: String::from_utf8(read(&stderr)?).map_err(io::Error::other)?,
        })
    }
    fn checked(&mut self, args: &[&str]) -> io::Result<Output> {
        let value = self.capture(args)?;
        if value.exit != 0 {
            return Err(invalid(value.log()));
        }
        Ok(value)
    }
    pub fn failure(&mut self, error: &io::Error) -> io::Result<()> {
        self.save(
            "failure.json",
            &json!({"native_roles_ready":false,"source_qualified":false,"error":error.to_string()}),
        )
    }
    fn compose_output(&mut self, args: &[&str], check: bool) -> io::Result<Output> {
        let mut argv = vec![
            "compose".to_owned(),
            "--project-name".into(),
            self.project.clone(),
            "--project-directory".into(),
            self.root.to_string_lossy().into_owned(),
            "--env-file".into(),
            "/dev/null".into(),
            "--file".into(),
            self.root
                .join("compose.yaml")
                .to_string_lossy()
                .into_owned(),
        ];
        if self.ingress == "persistent-queue" {
            let override_file = self.root.join(format!(
                "deploy/{}/persistent-queue/compose.yaml",
                self.platform
            ));
            unlinked(&override_file, false)?;
            argv.extend([
                "--file".into(),
                override_file.to_string_lossy().into_owned(),
            ]);
        }
        argv.extend(args.iter().map(|v| (*v).to_owned()));
        let refs: Vec<_> = argv.iter().map(String::as_str).collect();
        if check {
            self.checked(&refs)
        } else {
            self.capture(&refs)
        }
    }
}
impl Runtime for Docker {
    fn exclusive(&mut self) -> io::Result<()> {
        let rows = self.checked(&[
            "ps",
            "--format",
            r#"{{.Label "com.docker.compose.project"}}|{{.Label "io.x-k8s.kind.cluster"}}"#,
        ])?;
        for line in rows.stdout.lines() {
            let (project, cluster) = line
                .split_once('|')
                .ok_or_else(|| invalid("Malformed native project listing"))?;
            if [
                "clickstack-incident",
                "signoz-incident",
                "openobserve-incident",
                "grafana-incident",
            ]
            .contains(&cluster)
            {
                return Err(invalid(format!(
                    "Stop/preserve the telemetry kind lab first: {cluster}"
                )));
            }
            if project != self.project
                && (project.starts_with("obs-incident-platforms")
                    || project == "obs-clickstack-multi-instance")
            {
                return Err(invalid(format!(
                    "Stop/preserve the other telemetry lab first: {project}"
                )));
            }
        }
        self.existing.clear();
        let scope = format!("label=com.docker.compose.project={}", self.project);
        let existing =
            self.checked(&["ps", "--all", "--no-trunc", "--quiet", "--filter", &scope])?;
        for id in existing.stdout.split_whitespace() {
            if id.len() != 64
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err(invalid("Malformed full owned container ID"));
            }
            let inspected = self.checked(&["inspect", id])?;
            let rows: Value = serde_json::from_str(&inspected.stdout).map_err(io::Error::other)?;
            let row = rows
                .as_array()
                .filter(|r| r.len() == 1)
                .ok_or_else(|| invalid("Expected one owned container"))?
                .first()
                .unwrap();
            if row["Id"] != id
                || row["Config"]["Labels"]["com.docker.compose.project"] != self.project
                || row["Config"]["Labels"]["com.docker.compose.project.working_dir"]
                    != self.root.to_str().unwrap()
            {
                return Err(invalid(
                    "Existing Compose project belongs to another checkout",
                ));
            }
            self.existing.push(row.clone());
        }
        Ok(())
    }
    fn volumes(&mut self, config: &Value) -> io::Result<()> {
        let output = self.checked(&["volume", "ls", "--quiet"])?;
        let names: BTreeSet<_> = output.stdout.lines().collect();
        let grafana = [
            ("grafana-prometheus", "prometheus", "/prometheus"),
            ("grafana-loki", "loki", "/data"),
            ("grafana-tempo", "tempo", "/var/tempo"),
            ("grafana-app", "grafana", "/var/lib/grafana"),
            ("grafana-queue", "grafana-collector", "/data/queue"),
        ];
        let clickstack = [
            (
                "clickstack-clickhouse",
                "clickstack-clickhouse",
                "/var/lib/clickhouse",
            ),
            ("clickstack-mongo", "clickstack-mongo", "/data/db"),
            (
                "clickstack-mongo-config",
                "clickstack-mongo",
                "/data/configdb",
            ),
            (
                "clickstack-supervisor",
                "clickstack-collector",
                "/etc/otel/supervisor-data",
            ),
        ];
        let signoz = [
            (
                "signoz-clickhouse",
                "signoz-clickhouse",
                "/var/lib/clickhouse",
            ),
            (
                "signoz-keeper",
                "signoz-keeper",
                "/var/lib/clickhouse-keeper",
            ),
            (
                "signoz-keeper-image-data",
                "signoz-keeper",
                "/var/lib/clickhouse",
            ),
            (
                "signoz-postgres",
                "signoz-postgres",
                "/var/lib/postgresql/data",
            ),
            ("signoz-collector", "signoz-collector", "/var/tmp"),
        ];
        let mounts = match self.platform {
            "grafana" => &grafana[..],
            "signoz" => &signoz[..],
            _ => &clickstack[..],
        };
        for &(key, role, destination) in mounts {
            let expected = format!("{}_{}", self.project, key);
            if config["volumes"][key]["name"] != expected {
                return Err(invalid("Unexpected native volume configuration"));
            }
            if !names.contains(expected.as_str()) {
                continue;
            }
            let output = self.checked(&["volume", "inspect", &expected])?;
            let rows: Value = serde_json::from_str(&output.stdout).map_err(io::Error::other)?;
            let row = rows
                .as_array()
                .filter(|rows| rows.len() == 1)
                .ok_or_else(|| invalid("Expected one native volume"))?
                .first()
                .unwrap();
            let label_key = format!("lab.incident-platforms.{}-checkout", self.platform);
            let label = &row["Labels"][&label_key];
            let legacy = label.is_null() || label == "";
            let attached = self.existing.iter().any(|container| {
                container["Config"]["Labels"]["com.docker.compose.service"] == role
                    && container["Mounts"].as_array().is_some_and(|mounts| {
                        mounts.iter().any(|mount| {
                            mount["Type"] == "volume"
                                && mount["Name"] == expected
                                && mount["Destination"] == destination
                        })
                    })
            });
            if row["Name"] != expected
                || !(label == self.root.to_str().unwrap() || (legacy && attached))
            {
                return Err(invalid(format!(
                    "Unproven {} volume ownership: {expected}",
                    match self.platform {
                        "grafana" => "Grafana",
                        "signoz" => "SigNoz",
                        _ => "ClickStack",
                    }
                )));
            }
        }
        let roles = match self.platform {
            "clickstack" => &crate::clickstack::ROLES[..],
            "signoz" => &crate::signoz::ROLES[..],
            _ => &[],
        };
        for &(role, _, _) in roles {
            for mount in config["services"][role]["volumes"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if mount["type"] == "bind" {
                    let source = Path::new(
                        mount["source"]
                            .as_str()
                            .ok_or_else(|| invalid("Missing native bind source"))?,
                    );
                    if !source.starts_with(&self.root)
                        || source
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                    {
                        return Err(invalid("Native bind source leaves this checkout"));
                    }
                    unlinked(source, false)?;
                }
            }
        }
        if self.platform == "signoz" {
            let build = &config["services"]["signoz-clickhouse"]["build"];
            if build["context"].as_str() != self.root.join("docker").to_str()
                || build["dockerfile"] != "Dockerfile.signoz-clickhouse"
            {
                return Err(invalid("Unexpected native helper build context"));
            }
            unlinked(
                &self.root.join("docker/Dockerfile.signoz-clickhouse"),
                false,
            )?;
        }
        Ok(())
    }
    fn actors(&mut self) -> io::Result<bool> {
        Ok(!self
            .compose(&[
                "ps",
                "--quiet",
                "incident-workload",
                "incident-publisher",
                "incident-reader",
            ])?
            .stdout
            .trim()
            .is_empty())
    }
    fn compose(&mut self, args: &[&str]) -> io::Result<Output> {
        self.compose_output(args, true)
    }
    fn probe(&mut self, args: &[&str]) -> io::Result<Output> {
        self.compose_output(args, false)
    }
    fn logs(&mut self, id: &str) -> io::Result<Output> {
        self.capture_bounded(&["logs", id], Duration::from_secs(30))
    }
    fn tool(&mut self, args: &[&str], check: bool) -> io::Result<Output> {
        let mut argv = vec!["run", "--rm", "--no-deps", "incident-workload"];
        argv.extend_from_slice(args);
        self.compose_output(&argv, check)
    }
    fn owned(&mut self, role: &str) -> io::Result<Value> {
        let id = self
            .compose(&["ps", "--all", "--quiet", role])?
            .stdout
            .trim()
            .to_owned();
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(invalid(format!("Missing/ambiguous owned role: {role}")));
        }
        let output = self.checked(&["inspect", &id])?;
        let rows: Value = serde_json::from_str(&output.stdout).map_err(io::Error::other)?;
        let row = rows
            .as_array()
            .filter(|v| v.len() == 1)
            .ok_or_else(|| invalid("Expected one native role inspection"))?[0]
            .clone();
        let labels = &row["Config"]["Labels"];
        if row["Id"] != id
            || labels["com.docker.compose.project"] != self.project
            || labels["com.docker.compose.service"] != role
            || labels["com.docker.compose.project.working_dir"] != self.root.to_str().unwrap()
        {
            return Err(invalid("Foreign container"));
        }
        let reference = row["Config"]["Image"]
            .as_str()
            .ok_or_else(|| invalid("Missing role image"))?;
        if self.platform == "signoz" && role == "signoz-clickhouse" {
            if reference != crate::signoz::LOCAL_IMAGE {
                return Err(invalid("Unexpected native helper image"));
            }
            pinned(
                row["Image"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing helper image ID"))?,
            )?;
            let current = self.checked(&["image", "inspect", reference])?;
            let images: Value = serde_json::from_str(&current.stdout).map_err(io::Error::other)?;
            if images.as_array().is_none_or(|v| v.len() != 1) || images[0]["Id"] != row["Image"] {
                return Err(invalid(
                    "Retained helper differs from the current local build",
                ));
            }
        } else {
            pinned(reference)?;
        }
        Ok(row)
    }
    fn image_available(&mut self, image: &str) -> io::Result<bool> {
        pinned(image)?;
        Ok(self.capture(&["image", "inspect", image])?.exit == 0)
    }
    fn pull(&mut self, role: &str, image: &str) -> io::Result<()> {
        pinned(image)?;
        let output = self.capture(&["pull", image])?;
        self.text(&format!("{role}-pull.log"), &output.log())?;
        if output.exit != 0 {
            return Err(invalid("Anonymous pinned image pull failed"));
        }
        Ok(())
    }
    fn manifest(&mut self) -> io::Result<Value> {
        let output = self.tool(&["--mode=manifest"], true)?;
        let expected = self
            .manifest
            .as_object()
            .ok_or_else(|| invalid("Missing current workload source manifest"))?;
        let mut observed = serde_json::Map::new();
        for line in output.stdout.lines() {
            let mut fields = line.split_whitespace();
            let digest = fields
                .next()
                .ok_or_else(|| invalid("Malformed source manifest"))?;
            let name = fields
                .next()
                .ok_or_else(|| invalid("Malformed source manifest"))?;
            if fields.next().is_some()
                || !expected.contains_key(name)
                || observed.contains_key(name)
                || expected[name] != digest
            {
                return Err(invalid(format!("Workload image/source differs: {name}")));
            }
            observed.insert(name.into(), json!(digest));
        }
        if observed.keys().collect::<BTreeSet<_>>() != expected.keys().collect::<BTreeSet<_>>() {
            return Err(invalid("Workload image omitted or added source files"));
        }
        Ok(Value::Object(observed))
    }
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
        let mut text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
        text.push('\n');
        self.text(name, &text)
    }
    fn text(&mut self, name: &str, value: &str) -> io::Result<()> {
        let path = self.destination.join(name);
        let temporary = path.with_extension("next");
        let mut file = fresh(&temporary)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        fs::rename(temporary, path)?;
        File::open(&self.destination)?.sync_all()
    }
    fn clock(&self) -> Duration {
        self.started.elapsed()
    }
    fn pause(&mut self) {
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn denied_signals_never_wait_for_a_live_leader() -> io::Result<()> {
        fn denied(_: &mut Child) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EPERM))
        }
        fn ignored(_: &mut Child) -> io::Result<()> {
            Ok(())
        }
        for (signal, limit) in [
            (Child::kill as fn(&mut Child) -> io::Result<()>, 2),
            (denied, 1),
            (ignored, 3),
        ] {
            let mut child = ChildGroup::new(
                Command::new("/bin/sleep")
                    .arg("10")
                    .process_group(0)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let start = Instant::now();
            let result = child.reap(
                false,
                Some(io::Error::from_raw_os_error(libc::EPERM)),
                signal,
            );
            assert!(result.is_err());
            assert!(start.elapsed() < Duration::from_secs(limit));
            if !child.reaped {
                // Synthetic permission failures must not leak the real fixture.
                assert!(!child.exited()?);
                child.finish()?;
            }
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn zombie_exception_requires_the_waitable_leader_to_be_the_only_group_member() -> io::Result<()>
    {
        for descendant in [false, true] {
            let temporary = tempfile::tempdir()?;
            let marker = temporary.path().join("escaped");
            let script = if descendant {
                format!(
                    "(sleep 0.6; echo escaped > '{}') </dev/null >/dev/null 2>&1 &\nexit 42",
                    marker.display()
                )
            } else {
                "exit 42".into()
            };
            let mut child = ChildGroup::new(
                Command::new("/bin/sh")
                    .args(["-c", &script])
                    .process_group(0)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let start = Instant::now();
            while !child.exited()? {
                if start.elapsed() > Duration::from_secs(3) {
                    return Err(invalid("Disposable leader did not exit"));
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(child.zombie_only_group(), !descendant);
            assert_eq!(child.finish()?.code(), Some(42));
            thread::sleep(Duration::from_millis(900));
            assert!(!marker.exists());
        }
        Ok(())
    }
    #[test]
    fn exited_leader_cannot_leave_a_background_writer_on_success_or_failure() -> io::Result<()> {
        for code in [0, 42] {
            let temporary = tempfile::tempdir()?;
            let root = temporary.path().join("docker-compose");
            fs::create_dir(&root)?;
            fs::write(root.join("compose.yaml"), "services: {}\n")?;
            let program = root.join("fake-docker");
            fs::write(
                &program,
                format!(
                    "#!/bin/sh\n(sleep 0.6; echo escaped > \"$PLATFORM_BOOTSTRAP_ROOT/escaped\") </dev/null >/dev/null 2>&1 &\necho retained-leader-output\nexit {code}\n"
                ),
            )?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
            let root = root.canonicalize()?;
            let mut driver = Docker::open(
                &root,
                &json!({"docker":program,"endpoint":"unix:///synthetic.sock","project":"obs-incident-platforms","uid":501,"attempt":"b".repeat(32),"sources":{}}),
                "bootstrap",
            )?;
            let output = driver.capture_bounded(&["ps"], Duration::from_secs(3))?;
            assert_eq!(output.exit, code);
            assert_eq!(output.stdout, "retained-leader-output\n");
            thread::sleep(Duration::from_millis(900));
            assert!(!root.join("escaped").exists());
        }
        Ok(())
    }
    #[test]
    fn timeout_fences_live_leader_and_keeps_output() -> io::Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("docker-compose");
        fs::create_dir(&root)?;
        fs::write(root.join("compose.yaml"), "services: {}\n")?;
        let program = root.join("fake-docker");
        fs::write(&program, "#!/bin/sh\necho $$\nexec /bin/sleep 10\n")?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let root = root.canonicalize()?;
        let mut driver = Docker::open(
            &root,
            &json!({
                "docker":program,"endpoint":"unix:///synthetic.sock",
                "project":"obs-incident-platforms","uid":501,"attempt":"a".repeat(32),"sources":{}
            }),
            "bootstrap",
        )?;
        let started = Instant::now();
        let error = driver
            .capture_bounded(&["ps"], Duration::from_secs(1))
            .err()
            .ok_or_else(|| invalid("Expected timeout"))?;
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
        let output = fs::read_to_string(driver.destination.join("command-001.stdout"))?;
        let pid: i32 = output.trim().parse().map_err(io::Error::other)?;
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        Ok(())
    }
}
