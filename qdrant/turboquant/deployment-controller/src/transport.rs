use crate::{NativeResult, process::Runner, records, state};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

pub const PROJECT: &str = "qdrant-turboquant";
pub const PEERS: [&str; 3] = ["q0", "q1", "q2"];
pub const COLLECTIONS: [&str; 4] = ["float-ram", "float-disk", "scalar8", "turbo4"];
// Never persist a full inspection: a foreign same-name project can contain real
// environment credentials or health logs. Only custody fields are requested.
const CONTAINER_FORMAT: &str = r#"{"Id":{{json .Id}},"Image":{{json .Image}},"Config":{"Labels":{"com.docker.compose.project":{{json (index .Config.Labels "com.docker.compose.project")}},"com.docker.compose.project.working_dir":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"com.docker.compose.service":{{json (index .Config.Labels "com.docker.compose.service")}},"lab.qdrant.invocation":{{if index .Config.Labels "lab.qdrant.invocation"}}{{json (index .Config.Labels "lab.qdrant.invocation")}}{{else}}""{{end}},"lab.qdrant.replacement":{{if index .Config.Labels "lab.qdrant.replacement"}}{{json (index .Config.Labels "lab.qdrant.replacement")}}{{else}}""{{end}}}},"State":{"StartedAt":{{json .State.StartedAt}},"Running":{{json .State.Running}},"ExitCode":{{json .State.ExitCode}}},"Mounts":[{{range $i,$m := .Mounts}}{{if $i}},{{end}}{"Name":{{if eq (index $m "Type") "volume"}}{{json (index $m "Name")}}{{else}}""{{end}},"Source":{{if index $m "Source"}}{{json (index $m "Source")}}{{else}}""{{end}},"Destination":{{json $m.Destination}},"Type":{{json $m.Type}},"RW":{{json $m.RW}}}{{end}}]}"#;

#[derive(Debug)]
struct CommandFailure(String);
impl std::fmt::Display for CommandFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}
impl std::error::Error for CommandFailure {}
#[derive(Debug)]
pub struct ApiUnavailable(String);
impl std::fmt::Display for ApiUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}
impl std::error::Error for ApiUnavailable {}

pub fn identifier(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Container {
    pub id: String,
    pub image: String,
    pub service: String,
    pub started: String,
    pub running: bool,
    pub exit_code: i64,
    pub mounts: Value,
    pub token: String,
    pub replacement: String,
}

impl Container {
    pub fn unchanged(&self, observed: &Self, same_process: bool) -> NativeResult<()> {
        if self.id != observed.id
            || self.image != observed.image
            || self.service != observed.service
            || self.mounts != observed.mounts
            || self.token != observed.token
            || self.replacement != observed.replacement
            || (same_process && self.started != observed.started)
        {
            return Err("Owned container identity, image, storage or incarnation changed".into());
        }
        Ok(())
    }
}

pub struct Lab {
    pub root: PathBuf,
    pub runner: Runner,
    endpoint: String,
    config: PathBuf,
    config_bytes: Vec<u8>,
    daemon: String,
    recovering: Cell<bool>,
    compose_hash: String,
    deadline: Cell<Option<Instant>>,
    docker_program: PathBuf,
}

impl Lab {
    pub fn new(root: &Path, runner: Runner) -> NativeResult<Self> {
        state::real_tree(root, false)?;
        if root != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            || root.canonicalize()? != root
            || records::source(root)? != env!("QDRANT_CONTROLLER_SOURCE")
        {
            return Err("Controller requires its own unchanged checkout".into());
        }
        state::real_tree(&root.join("results"), false)?;
        match fs::symlink_metadata(root.join("results/controller-remote-unresolved.json")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => {
                return Err(
                    "Remote actor closure remains unresolved; manual diagnosis required".into(),
                );
            }
        }
        let endpoint =
            std::env::var("DOCKER_HOST").unwrap_or_else(|_| "unix:///var/run/docker.sock".into());
        let socket = endpoint
            .strip_prefix("unix:///")
            .ok_or("Only an explicit local Unix Docker endpoint is allowed")?;
        let socket = PathBuf::from("/").join(socket);
        if socket.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        }) || !fs::metadata(&socket)?.file_type().is_socket()
        {
            return Err("Invalid local Docker socket".into());
        }
        let config = root.join("results/controller-docker");
        state::real_tree(&config, true)?;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        match fs::DirBuilder::new().mode(0o700).create(&config) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        let metadata = fs::symlink_metadata(&config)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != unsafe { nix::libc::getuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("Unowned anonymous Docker config".into());
        }
        let mut plugins = Vec::new();
        let desktop = PathBuf::from("/Applications/Docker.app/Contents/Resources/cli-plugins");
        if desktop.join("docker-compose").is_file() {
            plugins.push(desktop);
        }
        let config_bytes = serde_json::to_vec(&json!({"cliPluginsExtraDirs":plugins}))?;
        let path = config.join("config.json");
        if records::present(&path)? {
            if records::read(&path)? != config_bytes {
                return Err("Anonymous Docker config changed".into());
            }
        } else {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(&config_bytes)?;
            file.sync_all()?;
        }
        let mut lab = Self {
            root: root.to_owned(),
            runner,
            endpoint,
            config,
            config_bytes,
            daemon: String::new(),
            recovering: Cell::new(false),
            compose_hash: records::digest(&root.join("docker-compose.yml"))?,
            deadline: Cell::new(None),
            docker_program: PathBuf::from("docker"),
        };
        lab.daemon = lab.docker(&["info".into(), "--format".into(), "{{.ID}}".into()], 30)?;
        if lab.daemon.trim().is_empty() {
            return Err("Missing Docker daemon identity".into());
        }
        lab.admit_project()?;
        Ok(lab)
    }

    pub fn recovery(&self) {
        self.recovering.set(true);
    }
    pub fn daemon(&self) -> &str {
        &self.daemon
    }
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
    pub fn deployment_digest(&self) -> &str {
        &self.compose_hash
    }
    pub fn set_deadline(&self, value: Option<Instant>) -> Option<Instant> {
        self.deadline.replace(value)
    }
    pub fn budget(&self, seconds: u64) -> NativeResult<u64> {
        if let Some(deadline) = self.deadline.get() {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or("Phase deadline exceeded before transport")?;
            Ok(seconds.min(remaining.as_secs().max(1)))
        } else {
            Ok(seconds)
        }
    }
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let program = program.as_ref();
        let mut command = Command::new(if program == std::ffi::OsStr::new("docker") {
            self.docker_program.as_os_str()
        } else {
            program
        });
        command.env_clear();
        for name in [
            "PATH",
            "LANG",
            "LC_ALL",
            "POINTS",
            "DIMENSIONS",
            "QUERIES",
            "HNSW_EF",
            "CONCURRENCY",
            "DURATION",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("COMPOSE_PROJECT_NAME", PROJECT)
            .env("DOCKER_CONFIG", &self.config)
            .env("DOCKER_HOST", &self.endpoint);
        command
    }
    fn source_check(&self) -> NativeResult<()> {
        if records::source(&self.root)? != env!("QDRANT_CONTROLLER_SOURCE")
            || records::digest(&self.root.join("docker-compose.yml"))? != self.compose_hash
            || records::read(&self.config.join("config.json"))? != self.config_bytes
        {
            return Err("Source, deployment or anonymous Docker config changed during case".into());
        }
        Ok(())
    }
    fn execute(&self, command: &mut Command, seconds: u64) -> NativeResult<String> {
        self.source_check()?;
        let seconds = self.budget(seconds)?;
        let result = if self.recovering.get() {
            self.runner.run_recovery(command, seconds)
        } else {
            self.runner.run(command, seconds)
        };
        self.source_check()?;
        let output = result?;
        if !output.status.success() {
            return Err(Box::new(CommandFailure(format!(
                "Owned command failed: {}; stderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(4096)
                    .collect::<String>()
            ))));
        }
        Ok(String::from_utf8(output.stdout)?)
    }
    pub fn docker(&self, args: &[String], seconds: u64) -> NativeResult<String> {
        let mut command = self.command("docker");
        command
            .args(["--host", &self.endpoint, "--config"])
            .arg(&self.config)
            .args(args);
        self.execute(&mut command, seconds)
    }
    pub fn bound(&self) -> NativeResult<()> {
        if self.docker(&["info".into(), "--format".into(), "{{.ID}}".into()], 30)? != self.daemon {
            return Err("Docker daemon identity changed".into());
        }
        Ok(())
    }
    pub fn compose(&self, args: &[String], seconds: u64) -> NativeResult<String> {
        self.bound()?;
        let mut fixed = vec![
            "compose".into(),
            "--env-file".into(),
            "/dev/null".into(),
            "--project-directory".into(),
            self.root.to_string_lossy().into_owned(),
            "--file".into(),
            self.root
                .join("docker-compose.yml")
                .to_string_lossy()
                .into_owned(),
            "--project-name".into(),
            PROJECT.into(),
        ];
        fixed.extend_from_slice(args);
        self.docker(&fixed, seconds)
    }
    fn admit_project(&self) -> NativeResult<()> {
        let ids = self.docker(
            &[
                "ps".into(),
                "-aq".into(),
                "--no-trunc".into(),
                "--filter".into(),
                format!("label=com.docker.compose.project={PROJECT}"),
            ],
            30,
        )?;
        for id in ids.split_whitespace() {
            self.inspect_id(id, None)?;
        }
        Ok(())
    }
    pub fn inspect_id(&self, id: &str, service: Option<&str>) -> NativeResult<Container> {
        if !identifier(id) {
            return Err("Expected immutable full container ID".into());
        }
        let row: Value = serde_json::from_str(&self.docker(
            &[
                "inspect".into(),
                "--format".into(),
                CONTAINER_FORMAT.into(),
                id.into(),
            ],
            30,
        )?)?;
        let labels = &row["Config"]["Labels"];
        if row["Id"] != id
            || labels["com.docker.compose.project"] != PROJECT
            || labels["com.docker.compose.project.working_dir"]
                != self.root.to_string_lossy().as_ref()
            || service.is_some_and(|name| labels["com.docker.compose.service"] != name)
        {
            return Err("Foreign or replaced Compose container".into());
        }
        let text = |value: &Value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or("Missing container identity string")
        };
        let image = text(&row["Image"])?;
        if !image.strip_prefix("sha256:").is_some_and(identifier) {
            return Err("Expected immutable container image ID".into());
        }
        Ok(Container {
            id: id.into(),
            image,
            service: text(&labels["com.docker.compose.service"])?,
            started: text(&row["State"]["StartedAt"])?,
            running: row["State"]["Running"]
                .as_bool()
                .ok_or("Invalid running state")?,
            exit_code: row["State"]["ExitCode"]
                .as_i64()
                .ok_or("Invalid exit code")?,
            mounts: row["Mounts"].clone(),
            token: labels["lab.qdrant.invocation"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            replacement: labels["lab.qdrant.replacement"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
        })
    }
    pub fn service(&self, service: &str) -> NativeResult<Container> {
        if !PEERS.contains(&service) {
            return Err("Unknown peer service".into());
        }
        let ids = self.docker(
            &[
                "ps".into(),
                "-aq".into(),
                "--no-trunc".into(),
                "--filter".into(),
                format!("label=com.docker.compose.project={PROJECT}"),
                "--filter".into(),
                format!("label=com.docker.compose.service={service}"),
            ],
            30,
        )?;
        let ids: Vec<_> = ids.split_whitespace().collect();
        if ids.len() != 1 {
            return Err("Expected exactly one owned peer".into());
        }
        self.inspect_id(ids[0], Some(service))
    }
    pub fn live_host(&self) -> NativeResult<Container> {
        for peer in PEERS {
            let row = self.service(peer)?;
            if row.running {
                return Ok(row);
            }
        }
        Err("No owned peer is running".into())
    }
    /// The unchanged Go probe uses the same API implementation as the original
    /// one-shot workload container. No additional long-running tool actor exists.
    pub fn api(&self, host: &str, method: &str, path: &str, body: &Value) -> NativeResult<Value> {
        if !PEERS.contains(&host)
            || !["GET", "POST", "DELETE"].contains(&method)
            || !path.starts_with('/')
            || path.chars().any(char::is_control)
        {
            return Err("Invalid local Qdrant API request".into());
        }
        let source = self.live_host()?;
        self.bound()?;
        let output = match self.docker(
            &[
                "exec".into(),
                source.id,
                "/probe".into(),
                "api".into(),
                host.into(),
                method.into(),
                path.into(),
                serde_json::to_string(body)?,
            ],
            150,
        ) {
            Ok(output) => output,
            Err(error) if error.downcast_ref::<CommandFailure>().is_some() => {
                return Err(Box::new(ApiUnavailable(error.to_string())));
            }
            Err(error) => return Err(error),
        };
        let envelope: Value = serde_json::from_str(&output)?;
        if envelope["status"] != "ok" {
            return Err("Qdrant API refused request; preserve command captures".into());
        }
        Ok(envelope["result"].clone())
    }
}

#[cfg(test)]
impl Lab {
    pub(crate) fn projected(root: PathBuf, docker: PathBuf) -> NativeResult<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let config = root.join("results/controller-docker");
        fs::DirBuilder::new().mode(0o700).create(&config)?;
        let config_bytes = b"{}".to_vec();
        fs::write(config.join("config.json"), &config_bytes)?;
        Ok(Self {
            runner: Runner::new(root.clone())?,
            compose_hash: records::digest(&root.join("docker-compose.yml"))?,
            root,
            endpoint: "unix:///projected-local.sock".into(),
            config,
            config_bytes,
            daemon: "projected-daemon\n".into(),
            recovering: Cell::new(false),
            deadline: Cell::new(None),
            docker_program: docker,
        })
    }
}
