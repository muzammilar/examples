use crate::{
    NativeResult, policy,
    process::{Runner, success},
    state,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
const FORMAT: &str = r#"{"id":{{json .Id}},"image":{{json .Image}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"root":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"started":{{json .State.StartedAt}},"running":{{json .State.Running}},"exit_code":{{json .State.ExitCode}},"token":{{if index .Config.Labels "lab.greptime.invocation"}}{{json (index .Config.Labels "lab.greptime.invocation")}}{{else}}""{{end}},"mounts":[{{range $i,$m := .Mounts}}{{if $i}},{{end}}{"name":{{if eq (index $m "Type") "volume"}}{{json (index $m "Name")}}{{else}}""{{end}},"destination":{{json $m.Destination}},"rw":{{json $m.RW}},"kind":{{json $m.Type}}}{{end}}]}"#;
const VOLUME: &str = r#"{"name":{{json .Name}},"project":{{json (index .Labels "com.docker.compose.project")}},"logical":{{json (index .Labels "com.docker.compose.volume")}},"created":{{json .CreatedAt}},"mountpoint":{{json .Mountpoint}}}"#;
pub struct Lab {
    pub(crate) root: PathBuf,
    pub(crate) project: String,
    pub(crate) runner: Runner,
    daemon: String,
    endpoint: String,
    config: PathBuf,
    config_bytes: Vec<u8>,
    recovery: std::cell::Cell<bool>,
    deadline: Option<std::time::Instant>,
}
fn string<'a>(v: &'a Value, k: &str) -> NativeResult<&'a str> {
    v[k].as_str().ok_or_else(|| format!("Missing {k}").into())
}
// Image custody is a transport fact; the pure policy keeps its existing schema.
fn image(row: &Value) -> NativeResult<&str> {
    let value = string(row, "image")?;
    let hex = value
        .strip_prefix("sha256:")
        .ok_or("Expected immutable image ID")?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("Expected immutable image ID".into());
    }
    Ok(value)
}
fn admit(mode: &str, request: &Value) -> NativeResult<Value> {
    let expected = image(&request["container"])?;
    if let Some(before) = request.get("before")
        && image(before)? != expected
    {
        return Err("Container image changed".into());
    }
    let mut policy_request = request.clone();
    policy_request["container"]
        .as_object_mut()
        .ok_or("Invalid container projection")?
        .remove("image");
    if let Some(before) = policy_request.get_mut("before") {
        before
            .as_object_mut()
            .ok_or("Invalid prior container projection")?
            .remove("image");
    }
    let mut result = policy::evaluate(mode, &policy_request)?;
    if mode == "container" {
        result["image"] = json!(expected);
    }
    Ok(result)
}
fn publish_receipt(path: &Path, value: &Value, replace: bool) -> NativeResult<()> {
    use std::os::unix::fs::OpenOptionsExt;
    state::real_tree(path.parent().ok_or("Missing receipt parent")?, false)?;
    let temp = path.with_file_name(format!(".controller-{}", state::unique_name()?));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let outcome = (|| -> NativeResult<()> {
        serde_json::to_writer_pretty(&mut file, value)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        if replace {
            fs::rename(&temp, path)?
        } else {
            fs::hard_link(&temp, path)?;
        }
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    if temp.exists() {
        fs::remove_file(temp)?;
    }
    outcome
}
impl Lab {
    pub fn new(q: &Value) -> NativeResult<Self> {
        Self::with_deadline(q, None)
    }
    fn with_deadline(q: &Value, deadline: Option<std::time::Instant>) -> NativeResult<Self> {
        let root = PathBuf::from(string(q, "root")?);
        state::real_tree(&root, false)?;
        if root.canonicalize()? != root {
            return Err("Noncanonical example root".into());
        }
        let project = string(q, "project")?.to_owned();
        if project.is_empty()
            || !project
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
        {
            return Err("Invalid Compose project".into());
        }
        state::real_tree(&root.join("results"), false)?;
        state::fence_guard(&root)?;
        match fs::symlink_metadata(root.join("results/.archive-pending")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("Pending or inaccessible archive".into()),
        }
        let endpoint = q
            .get("endpoint")
            .map(|v| v.as_str().ok_or("Invalid endpoint"))
            .transpose()?
            .map(str::to_owned)
            .unwrap_or_else(|| {
                std::env::var("DOCKER_HOST")
                    .unwrap_or_else(|_| "unix:///var/run/docker.sock".into())
            });
        if !endpoint.starts_with("unix:///") || endpoint.chars().any(char::is_control) {
            return Err("Only an explicit local Unix Docker endpoint is allowed".into());
        }
        let config = root.join("results/controller-docker");
        state::real_tree(&config, true)?;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
        match fs::DirBuilder::new().mode(0o700).create(&config) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let metadata = fs::symlink_metadata(&config)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != unsafe { nix::libc::getuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("Unowned private Docker config directory".into());
        }
        let mut plugins = Vec::new();
        if let Some(paths) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&paths) {
                let p = directory.join("docker-compose");
                if p.is_file() {
                    plugins.push(
                        p.canonicalize()?
                            .parent()
                            .ok_or("Missing plugin parent")?
                            .to_path_buf(),
                    );
                    break;
                }
            }
        }
        let app = PathBuf::from("/Applications/Docker.app/Contents/Resources/cli-plugins");
        if app.join("docker-compose").is_file() {
            plugins.push(app);
        }
        let expected = serde_json::to_vec(&json!({"cliPluginsExtraDirs":plugins}))?;
        let path = config.join("config.json");
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
                if fs::read(&path)? != expected {
                    return Err("Private anonymous Docker config changed".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)?;
                f.write_all(&expected)?;
                f.sync_all()?;
            }
            _ => return Err("Unowned private Docker config".into()),
        }
        let runner = Runner::new(root.clone())?;
        let mut lab = Self {
            root,
            project,
            runner,
            daemon: String::new(),
            endpoint,
            config,
            config_bytes: expected,
            recovery: std::cell::Cell::new(false),
            deadline,
        };
        lab.daemon = lab.run(&["info", "--format", "{{.ID}}"])?;
        if lab.daemon.is_empty()
            || q.get("daemon")
                .is_some_and(|v| v.as_str() != Some(&lab.daemon))
        {
            return Err("Docker daemon identity changed".into());
        }
        lab.admit_project()?;
        Ok(lab)
    }
    fn admit_project(&self) -> NativeResult<()> {
        for identity in self
            .run(&[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.project),
            ])?
            .split_whitespace()
        {
            let row: Value =
                serde_json::from_str(&self.run(&["inspect", "--format", FORMAT, identity])?)?;
            if row["project"] != self.project || row["root"] != json!(self.root) {
                self.record(&row)?;
                return Err("Foreign same-name Compose project".into());
            }
        }
        Ok(())
    }
    fn service_ids(&self, service: &str) -> NativeResult<Vec<String>> {
        self.bound()?;
        Ok(self
            .run(&[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.project),
                "--filter",
                &format!("label=com.docker.compose.service={service}"),
            ])?
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    }
    fn volume_names(&self) -> NativeResult<Vec<String>> {
        self.bound()?;
        Ok(self
            .run(&["volume", "ls", "--format", "{{.Name}}"])?
            .lines()
            .map(str::to_owned)
            .collect())
    }
    fn factory_path(&self, service: &str) -> NativeResult<PathBuf> {
        if !["data0", "data1", "data2"].contains(&service) {
            return Err("Invalid disk-factory service".into());
        }
        Ok(self
            .root
            .join(format!("results/controller-disk-{service}.json")))
    }
    fn load_receipt(&self, path: &Path) -> NativeResult<Value> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        state::real_tree(path.parent().ok_or("Missing receipt parent")?, false)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)?;
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.len() > 1024 * 1024
            || metadata.uid() != unsafe { nix::libc::getuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("Invalid disk-factory receipt".into());
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 || bytes.contains(&0) {
            return Err("Invalid disk-factory receipt framing".into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
    fn save_receipt(
        &self,
        path: &Path,
        value: &Value,
        previous: Option<&Value>,
    ) -> NativeResult<()> {
        if let Some(old) = previous
            && &self.load_receipt(path)? != old
        {
            return Err("Disk-factory receipt changed".into());
        }
        publish_receipt(path, value, previous.is_some())
    }

    fn restore_victim(&self, q: &Value) -> NativeResult<Value> {
        let service = string(q, "service")?;
        let before = &q["before"];
        image(before)?;
        let path = self.factory_path(service)?;
        let has_receipt = match fs::symlink_metadata(&path) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if !has_receipt {
            let row = self.inspect(q)?;
            if row["running"] == false {
                self.bound()?;
                self.run(&["start", string(&row, "id")?])?;
            }
            let mut after = q.clone();
            after["running"] = json!(true);
            return self.inspect(&after);
        }
        let receipt = self.load_receipt(&path)?;
        if receipt["format"] != 1
            || receipt["case"] != "disk"
            || receipt["root"] != json!(self.root)
            || receipt["project"] != self.project
            || receipt["daemon"] != self.daemon
            || receipt["endpoint"] != self.endpoint
            || receipt["source_sha256"] != env!("CONTROLLER_SOURCE_SHA256")
            || receipt["before"] != *before
        {
            return Err("Foreign disk-factory receipt".into());
        }
        self.admit_project()?;
        let ids = self.service_ids(service)?;
        if ids.len() > 1 {
            return Err("Multiple disk-factory containers".into());
        }
        if let Some(identity) = ids.first() {
            let expected = if identity == string(before, "id")? {
                before
            } else if receipt["recovered"].is_object() {
                &receipt["recovered"]
            } else {
                return Err("Unrecognized replacement datanode".into());
            };
            let mut request = q.clone();
            request["before"] = expected.clone();
            let row = self.inspect(&request)?;
            let current: Value = serde_json::from_str(&self.run(&[
                "volume",
                "inspect",
                "--format",
                VOLUME,
                string(&receipt["volume"], "name")?,
            ])?)?;
            let expected_volume = if identity == string(before, "id")? {
                &receipt["volume"]
            } else {
                &receipt["replacement_volume"]
            };
            if &current != expected_volume {
                return Err("Disk-factory volume changed".into());
            }
            if row["running"] == false {
                self.bound()?;
                self.run(&["start", identity])?;
            }
            request["running"] = json!(true);
            return self.inspect(&request);
        }
        if !receipt["recovered"].is_null() {
            return Err("Sealed replacement disappeared".into());
        }
        let all = self.run(&["ps", "-aq", "--no-trunc"])?;
        if all
            .split_whitespace()
            .any(|id| Some(id) == before["id"].as_str())
        {
            return Err("Original datanode still exists outside its service".into());
        }
        let name = string(&receipt["volume"], "name")?;
        if self.volume_names()?.iter().any(|v| v == name) {
            let current: Value =
                serde_json::from_str(&self.run(&["volume", "inspect", "--format", VOLUME, name])?)?;
            if current != receipt["volume"] {
                return Err("Unrecognized disk-factory volume".into());
            }
            self.bound()?;
            self.run(&["volume", "rm", name])?;
        }
        self.admit_project()?;
        if !self.service_ids(service)?.is_empty() || self.volume_names()?.iter().any(|v| v == name)
        {
            return Err("Disk-factory resource appeared before creation".into());
        }
        let override_path = self
            .root
            .join("results/controller-attempts")
            .join(format!("{}-factory-image.json", state::unique_name()?));
        self.save_receipt(
            &override_path,
            &json!({"services":{service:{"image":image(before)?}}}),
            None,
        )?;
        let mut command = self.command();
        command
            .args(["compose", "--env-file", "/dev/null", "--project-directory"])
            .arg(&self.root)
            .arg("--file")
            .arg(self.root.join("docker-compose.yml"))
            .arg("--file")
            .arg(&override_path)
            .args([
                "--project-name",
                &self.project,
                "up",
                "--no-build",
                "--pull",
                "never",
                "--no-deps",
                "-d",
                "--wait",
                service,
            ]);
        self.bound()?;
        success(
            self.execute_command(&mut command, 300)?,
            "Recreate exact owned datanode",
        )?;
        let row = self.inspect(&json!({"service":service,"running":true}))?;
        if image(&row)? != image(before)? {
            return Err("Replacement image differs from the sealed original image".into());
        }
        if row["id"] == before["id"] {
            return Err("Disk-factory did not replace the original container".into());
        }
        let volume: Value =
            serde_json::from_str(&self.run(&["volume", "inspect", "--format", VOLUME, name])?)?;
        admit(
            "volume",
            &json!({"container":row,"volume":volume,"service":service,"root":self.root,"project":self.project}),
        )?;
        if volume["created"] == receipt["volume"]["created"] {
            return Err("Disk-factory did not replace storage".into());
        }
        let mut finished = receipt.clone();
        finished["recovered"] = row.clone();
        finished["replacement_volume"] = volume;
        self.save_receipt(&path, &finished, Some(&receipt))?;
        Ok(row)
    }
    fn command(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .arg("--host")
            .arg(&self.endpoint)
            .arg("--config")
            .arg(&self.config);
        for name in [
            "DOCKER_CONTEXT",
            "DOCKER_HOST",
            "DOCKER_CONFIG",
            "DOCKER_AUTH_CONFIG",
            "DOCKER_TLS_VERIFY",
            "DOCKER_CERT_PATH",
            "COMPOSE_FILE",
            "COMPOSE_PROFILES",
            "COMPOSE_ENV_FILES",
        ] {
            command.env_remove(name);
        }
        command
            .env("DOCKER_HOST", &self.endpoint)
            .env("DOCKER_CONFIG", &self.config)
            .env("HOME", &self.config);
        command
            .env("COMPOSE_PROJECT_NAME", &self.project)
            .env("COMPOSE_DISABLE_ENV_FILE", "1");
        command
    }
    pub(crate) fn recovery(&self) {
        self.recovery.set(true);
    }
    fn execute_command(
        &self,
        command: &mut Command,
        seconds: u64,
    ) -> NativeResult<std::process::Output> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        state::real_tree(&self.config, false)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.config.join("config.json"))?;
        if !file.metadata()?.is_file() {
            return Err("Private Docker config is not regular".into());
        }
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        if bytes != self.config_bytes {
            return Err("Private Docker config changed".into());
        }
        let seconds = if let Some(deadline) = self.deadline {
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .ok_or("WAL bootstrap overall deadline exceeded")?
                .as_secs();
            if remaining == 0 {
                return Err("WAL bootstrap overall deadline exceeded".into());
            }
            seconds.min(remaining)
        } else {
            seconds
        };
        if self.recovery.get() {
            self.runner.run_recovery(command, seconds)
        } else {
            self.runner.run(command, seconds)
        }
    }
    fn run(&self, args: &[&str]) -> NativeResult<String> {
        success(
            self.execute_command(self.command().args(args), 300)?,
            "Docker operation",
        )
    }
    fn bound(&self) -> NativeResult<()> {
        if self.run(&["info", "--format", "{{.ID}}"])? != self.daemon {
            Err("Docker daemon identity changed".into())
        } else {
            Ok(())
        }
    }
    fn record(&self, v: &Value) -> NativeResult<()> {
        let dir = self.root.join("results/controller-attempts");
        state::real_tree(&dir, true)?;
        fs::create_dir_all(&dir)?;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(format!("{}.json", state::unique_name()?)))?;
        serde_json::to_writer(&mut f, v)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    }
    fn inspect(&self, q: &Value) -> NativeResult<Value> {
        self.bound()?;
        let service = string(q, "service")?;
        let name = if let Some(name) = q.get("name") {
            name.as_str().ok_or("Invalid actor name")?.to_owned()
        } else {
            let ids = self.run(&[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.project),
                "--filter",
                &format!("label=com.docker.compose.service={service}"),
            ])?;
            let ids = ids.split_whitespace().collect::<Vec<_>>();
            if ids.len() != 1 {
                return Err("Expected exactly one owned service".into());
            }
            ids[0].to_owned()
        };
        let row: Value = serde_json::from_str(&self.run(&["inspect", "--format", FORMAT, &name])?)?;
        self.record(&row)?;
        let mut request = q.clone();
        request["container"] = row;
        request["project"] = json!(self.project);
        request["root"] = json!(self.root);
        admit("container", &request)
    }
    fn names(&self) -> NativeResult<Vec<String>> {
        self.bound()?;
        Ok(self
            .run(&["ps", "-a", "--format", "{{.Names}}"])?
            .lines()
            .map(str::to_owned)
            .collect())
    }
    pub fn execute(&self, q: &Value) -> NativeResult<Value> {
        match string(q, "action")? {
            "restore-victim" => self.restore_victim(q),
            "begin-case" => {
                let case = string(q, "case")?;
                if !["process", "disk", "scale-out", "scale-in"].contains(&case) {
                    return Err("Unknown operation case".into());
                }
                let result = if case.starts_with("scale-") {
                    format!("{case}-result.json")
                } else {
                    format!("fault-{case}-result.json")
                };
                for name in [
                    result,
                    format!("stop-{case}"),
                    format!("reads-{case}.jsonl"),
                    format!("fault-{case}.jsonl"),
                    format!("fault-{case}-reconciliation.json"),
                    format!("{case}-observations.json"),
                ] {
                    match fs::symlink_metadata(self.root.join("results").join(name)) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                        _ => {
                            return Err(
                                "Retained or inaccessible case evidence; use a fresh lifecycle"
                                    .into(),
                            );
                        }
                    }
                }
                Ok(Value::Null)
            }
            "query" => {
                let service = string(q, "service")?;
                if !["front0", "front1"].contains(&service) {
                    return Err("Invalid SQL endpoint".into());
                }
                let mut request = q.clone();
                request["running"] = json!(true);
                let row = self.inspect(&request)?;
                self.bound()?;
                let sql = string(q, "sql")?;
                if sql.len() > 4096 || sql.chars().any(char::is_control) {
                    return Err("Invalid SQL request".into());
                }
                let output = self.run(&[
                    "exec",
                    string(&row, "id")?,
                    "curl",
                    "--max-time",
                    "60",
                    "-fsS",
                    "--data-urlencode",
                    &format!("sql={sql}"),
                    "http://localhost:4000/v1/sql",
                ])?;
                let result: Value = serde_json::from_str(&output)?;
                if result
                    .get("error")
                    .is_some_and(|v| !v.is_null() && v != &json!(""))
                    || result.get("code").is_some_and(|v| v != &json!(0))
                {
                    return Err("Native SQL query failed; see captures".into());
                }
                let rows = result["output"][0]["records"]["rows"]
                    .as_array()
                    .ok_or("Missing native SQL rows")?;
                Ok(json!(rows))
            }
            "start-actor" => {
                let name = string(q, "name")?;
                let token = string(q, "token")?;
                let case = string(q, "case")?;
                let service = string(q, "service")?;
                if !["process", "disk", "scale-out", "scale-in"].contains(&case)
                    || token.len() != 32
                    || !token.bytes().all(|b| b.is_ascii_hexdigit())
                    || name != format!("{}-{service}-{case}", self.project)
                {
                    return Err("Invalid workload invocation".into());
                }
                let command = match service {
                    "client" => "churn",
                    "observer" => "watch",
                    _ => return Err("Invalid actor role".into()),
                };
                if self.names()?.iter().any(|n| n == name) {
                    return Err("Retained workload actor exists".into());
                }
                self.record(q)?;
                self.bound()?;
                let mut cmd = self.command();
                cmd.args(["compose", "--env-file", "/dev/null", "--project-directory"])
                    .arg(&self.root)
                    .arg("--file")
                    .arg(self.root.join("docker-compose.yml"))
                    .args([
                        "--project-name",
                        &self.project,
                        "run",
                        "--detach",
                        "--no-deps",
                        "--name",
                        name,
                        "--label",
                        &format!("lab.greptime.invocation={token}"),
                        "-e",
                        &format!("FAULT_CASE={case}"),
                        service,
                        command,
                    ]);
                let launched = success(
                    self.execute_command(&mut cmd, 60)?,
                    "Create owned workload actor",
                )?;
                let row = self.inspect(q)?;
                if launched.len() != 64 || row["id"] != launched {
                    return Err("Workload actor differs from native creation receipt".into());
                }
                Ok(row)
            }
            "finish-actor" => {
                let row = self.inspect(q)?;
                self.bound()?;
                success(
                    self.runner
                        .run(self.command().args(["wait", string(&row, "id")?]), 150)?,
                    "Wait workload actor",
                )?;
                let mut done = q.clone();
                done["running"] = json!(false);
                done["exit_code"] = json!(0);
                let observed = self.inspect(&done)?;
                self.bound()?;
                let logs = self.run(&["logs", string(&row, "id")?])?;
                let case = string(q, "case")?;
                let role = string(q, "service")?;
                if !["process", "disk", "scale-out", "scale-in"].contains(&case)
                    || !["client", "observer"].contains(&role)
                {
                    return Err("Invalid actor log path".into());
                }
                let filename = if role == "client" {
                    if case.starts_with("scale-") {
                        format!("{case}-load.log")
                    } else {
                        format!("fault-{case}-load.log")
                    }
                } else {
                    format!("{case}-reader.log")
                };
                let mut file = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(self.root.join("results").join(filename))?;
                file.write_all(logs.as_bytes())?;
                file.sync_all()?;
                self.inspect(&done)?;
                Ok(observed)
            }
            "inspect" => self.inspect(q),
            "stop-actor" => {
                if !self
                    .names()?
                    .iter()
                    .any(|n| Some(n.as_str()) == q["name"].as_str())
                {
                    return Ok(Value::Null);
                }
                let row = self.inspect(q)?;
                self.bound()?;
                self.run(&["stop", "--time", "5", string(&row, "id")?])?;
                self.run(&["logs", string(&row, "id")?])?;
                Ok(Value::Null)
            }
            "mutate" => {
                let row = self.inspect(q)?;
                self.bound()?;
                let op = string(q, "operation")?;
                let service = string(q, "service")?;
                if !q["before"].is_object() || q["same_process"] != true || q["running"] != true {
                    return Err("Missing exact live mutation custody".into());
                }
                let args = match op {
                    "kill" if ["data0", "data1", "data2"].contains(&service) => {
                        vec!["kill", "--signal", "SIGKILL"]
                    }
                    "stop" if ["data3", "data4"].contains(&service) => vec!["stop", "--time", "10"],
                    _ => return Err("Unknown owned container mutation".into()),
                };
                let mut args = args;
                args.push(string(&row, "id")?);
                self.run(&args)?;
                Ok(Value::Null)
            }
            "volume" | "remove-volume" => {
                let row = self.inspect(q)?;
                if row["running"] != false {
                    return Err("Volume owner is not stopped".into());
                }
                let service = string(q, "service")?;
                let name = format!("{}_gt-{service}", self.project);
                let volume: Value = serde_json::from_str(
                    &self.run(&["volume", "inspect", "--format", VOLUME, &name])?,
                )?;
                self.record(&volume)?;
                let mut request = q.clone();
                request["container"] = row;
                request["volume"] = volume;
                request["project"] = json!(self.project);
                request["root"] = json!(self.root);
                let result = admit("volume", &request)?;
                if q["action"] == "remove-volume" {
                    if q.get("before_volume").is_none() {
                        return Err("Missing sealed original volume".into());
                    }
                    if q["case"] != "disk" {
                        return Err("Missing disk-factory case".into());
                    }
                    let receipt = json!({"format":1,"case":"disk","root":self.root,"project":self.project,"daemon":self.daemon,"endpoint":self.endpoint,"source_sha256":env!("CONTROLLER_SOURCE_SHA256"),"before":q["before"],"volume":result,"recovered":null});
                    self.save_receipt(&self.factory_path(service)?, &receipt, None)?;
                    self.bound()?;
                    self.run(&["rm", string(&request["container"], "id")?])?;
                    let after: Value = serde_json::from_str(
                        &self.run(&["volume", "inspect", "--format", VOLUME, &name])?,
                    )?;
                    if after != result {
                        return Err("Volume changed after owner removal".into());
                    }
                    self.bound()?;
                    self.run(&["volume", "rm", &name])?;
                }
                Ok(result)
            }
            "compose" => {
                self.bound()?;
                self.admit_project()?;
                let args = q["args"]
                    .as_array()
                    .ok_or("Missing Compose args")?
                    .iter()
                    .map(|v| v.as_str().ok_or("Nonstring Compose argument"))
                    .collect::<Result<Vec<_>, _>>()?;
                let allowed = args
                    == ["--profile", "scale", "up", "-d", "--wait", "data3", "data4"]
                    || (args.len() == 4
                        && args[..3] == ["up", "-d", "--wait"]
                        && ["data0", "data1", "data2"].contains(&args[3]))
                    || args == ["run", "--rm", "client", "verify"]
                    || (args.len() == 6
                        && args[..3] == ["run", "--rm", "-e"]
                        && [
                            "FAULT_CASE=process",
                            "FAULT_CASE=disk",
                            "FAULT_CASE=scale-out",
                            "FAULT_CASE=scale-in",
                        ]
                        .contains(&args[3])
                        && args[4..] == ["client", "verify-fault"]);
                if !allowed {
                    return Err("Unsupported scoped Compose command".into());
                }
                let mut command = self.command();
                command
                    .args(["compose", "--env-file", "/dev/null", "--project-directory"])
                    .arg(&self.root)
                    .args(["--file"])
                    .arg(self.root.join("docker-compose.yml"))
                    .args(["--project-name", &self.project])
                    .args(args);
                Ok(json!(success(
                    self.execute_command(&mut command, 300)?,
                    "Compose operation"
                )?))
            }
            _ => Err("Unknown local transport action".into()),
        }
    }
}
const WAL_NO_OP: &str = "0 key= value-bytes=0";
fn wal_noops(records: &std::collections::BTreeMap<String, String>) -> bool {
    records.len() == 12
        && (0..12).all(|index| {
            records
                .get(&format!("greptimedb_wal_topic_{index}"))
                .is_some_and(|row| row == WAL_NO_OP)
        })
}
pub fn check_bootstrap(root: &Path, project: &str) -> NativeResult<()> {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let until = started + Duration::from_secs(60);
    let mut receipt = json!({"format":1,"root":root,"project":project,"source_sha256":env!("CONTROLLER_SOURCE_SHA256"),"safe":false,"offset_zero":{},"broker":null,"daemon":null,"error":null});
    let mut records = std::collections::BTreeMap::new();
    let outcome = (|| -> NativeResult<()> {
        let lab = Lab::with_deadline(&json!({"root":root,"project":project}), Some(until))?;
        receipt["daemon"] = json!(lab.daemon);
        receipt["endpoint"] = json!(lab.endpoint);
        let broker = lab.inspect(&json!({"service":"wal0","running":true}))?;
        receipt["broker"] = broker.clone();
        for index in 0..12 {
            let topic = format!("greptimedb_wal_topic_{index}");
            lab.inspect(
                &json!({"service":"wal0","running":true,"before":broker,"same_process":true}),
            )?;
            lab.bound()?;
            let row = success(
                lab.execute_command(
                    lab.command().args([
                        "exec",
                        string(&broker, "id")?,
                        "rpk",
                        "topic",
                        "consume",
                        &topic,
                        "--partitions",
                        "0",
                        "--offset",
                        "0",
                        "--num",
                        "1",
                        "--format",
                        "%o key=%k value-bytes=%V\n",
                    ]),
                    20,
                )?,
                "Read WAL offset zero",
            )?;
            records.insert(topic.clone(), row.clone());
            if row != WAL_NO_OP {
                return Err(format!("Unsafe WAL bootstrap in {topic}: offset zero is not the native empty no-op; refusing ingestion; preserve data and inspect receipt").into());
            }
        }
        if Instant::now() >= until {
            return Err("WAL bootstrap overall deadline exceeded".into());
        }
        if !wal_noops(&records) {
            return Err("Incomplete WAL bootstrap observation".into());
        }
        Ok(())
    })();
    receipt["offset_zero"] = serde_json::to_value(&records)?;
    receipt["elapsed_seconds"] = json!(started.elapsed().as_secs_f64());
    receipt["safe"] = json!(outcome.is_ok());
    if let Err(error) = &outcome {
        receipt["error"] = json!(error.to_string());
    }
    let path = root.join("results").join(format!(
        "wal-bootstrap-check-{}.json",
        state::unique_name()?
    ));
    let publication = publish_receipt(&path, &receipt, false);
    match outcome {
        Err(error) => {
            if let Err(publication) = publication {
                eprintln!("Preserving WAL rejection also failed: {publication}");
            } else {
                eprintln!("WAL rejection receipt: {}", path.display());
            }
            Err(error)
        }
        Ok(()) => {
            publication?;
            println!(
                "All12 WAL partition-zero records contain native no-ops; receipt: {}",
                path.display()
            );
            Ok(())
        }
    }
}
pub fn configure(root: &Path) -> NativeResult<()> {
    state::real_tree(root, false)?;
    state::fence_guard(root)?;
    state::real_tree(&root.join("results"), true)?;
    let out = root.join("config/generated");
    state::real_tree(&out, true)?;
    fs::create_dir_all(&out)?;
    for (name, body) in crate::config::files()
        .as_object()
        .ok_or("Invalid static configuration")?
    {
        let target = out.join(name);
        match fs::symlink_metadata(&target) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
                use std::io::Read;
                use std::os::unix::fs::OpenOptionsExt;
                let mut actual = Vec::new();
                let file = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                    .open(&target)?;
                if !file.metadata()?.is_file() {
                    return Err("Unowned existing configuration".into());
                }
                file.take(1024 * 1024).read_to_end(&mut actual)?;
                if actual
                    != body
                        .as_str()
                        .ok_or("Invalid static configuration")?
                        .as_bytes()
                {
                    return Err(
                        "Preserve differing generated configuration before regenerating".into(),
                    );
                }
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("Unowned generated configuration".into()),
        }
        let temp = out.join(format!(".{}", state::unique_name()?));
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        f.write_all(
            body.as_str()
                .ok_or("Invalid static config body")?
                .as_bytes(),
        )?;
        f.sync_all()?;
        fs::hard_link(&temp, target)?;
        fs::remove_file(temp)?;
    }
    fs::File::open(out)?.sync_all()?;
    let results = root.join("results");
    state::real_tree(&results, true)?;
    fs::create_dir_all(results)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    static ENVIRONMENT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    struct Environment(Option<std::ffi::OsString>);
    impl Drop for Environment {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(value) => std::env::set_var("PATH", value),
                    None => std::env::remove_var("PATH"),
                }
            }
        }
    }
    fn fixture() -> (tempfile::TempDir, Value) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(".build");
        state::real_tree(&root, false).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("controller-native-fixture.")
            .tempdir_in(root)
            .unwrap();
        fs::create_dir(temp.path().join("results")).unwrap();
        fs::create_dir(temp.path().join("bin")).unwrap();
        let row = json!({"id":"a".repeat(64),"image":format!("sha256:{}","1".repeat(64)),"project":"greptime-telemetry","root":temp.path(),"service":"data0","started":"2026-11-15T00:00:00Z","running":false,"exit_code":137,"token":"","mounts":[{"name":"greptime-telemetry_gt-data0","destination":"/data","rw":true,"kind":"volume"}]});
        let volume = json!({"name":"greptime-telemetry_gt-data0","project":"greptime-telemetry","logical":"gt-data0","created":"2026-11-15T00:00:00Z","mountpoint":"/native/volumes/greptime-telemetry_gt-data0/_data"});
        fs::write(
            temp.path().join("state.json"),
            serde_json::to_vec(&json!({"container":row,"volume":volume})).unwrap(),
        )
        .unwrap();
        let script = temp.path().join("bin/docker");
        fs::write(&script,r#"#!/usr/bin/python3
import json,os,pathlib,sys
root=pathlib.Path(__file__).parent.parent
path=root/'state.json';state=json.loads(path.read_text());args=sys.argv[1:]
assert args[0]=='--host' and args[1].startswith('unix:///') and args[2]=='--config'
assert 'DOCKER_CONTEXT' not in os.environ and 'DOCKER_AUTH_CONFIG' not in os.environ
with (root/'calls.jsonl').open('a') as stream:stream.write(json.dumps(args)+'\n')
args=args[4:];row=state['container']
if args[0]=='info': print('fixture-daemon')
elif args[0]=='ps':
 if row:
  print('greptime-telemetry-data0-1' if '{{.Names}}' in args else row['id'])
elif args[0]=='inspect':
 if not row or args[-1]!=row['id']:sys.exit(3)
 print(json.dumps(row))
elif args[:2]==['volume','inspect']:
 if state['volume'] is None:sys.exit(3)
 print(json.dumps(state['volume']))
elif args[:2]==['volume','ls']:
 if state['volume']:print(state['volume']['name'])
elif args[0]=='rm':
 assert row and args[-1]==row['id'];state['container']=None
elif args[:2]==['volume','rm']:
 if state.get('fail_volume_remove'):sys.exit(3)
 state['volume']=None
elif args[0]=='start':
 assert row and args[-1]==row['id'];row['running']=True;row['started']='2026-11-15T01:00:00Z'
elif args[0]=='compose':
 assert args[1:3]==['--env-file','/dev/null']
 assert state['container'] is None and state['volume'] is None
 assert '--no-build' in args and args[args.index('--pull')+1]=='never'
 files=[args[i+1] for i,value in enumerate(args[:-1]) if value=='--file']
 assert len(files)==2
 pinned=json.loads(pathlib.Path(files[1]).read_text())['services']['data0']['image']
 assert pinned==state['original']['image']
 state['container']=dict(state['original'],id='b'*64,image=state.get('factory_image',pinned),running=True,exit_code=0,started='2026-11-15T01:00:00Z')
 state['volume']=dict(state['original_volume'],created='2026-11-15T01:00:00Z')
else:sys.exit(5)
path.write_text(json.dumps(state))
"#).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        (temp, row)
    }
    fn environment(temp: &Path) -> Environment {
        let old = std::env::var_os("PATH");
        unsafe {
            std::env::set_var(
                "PATH",
                format!("{}:/usr/bin:/bin", temp.join("bin").display()),
            )
        }
        Environment(old)
    }
    fn state(temp: &Path) -> Value {
        serde_json::from_slice(&fs::read(temp.join("state.json")).unwrap()).unwrap()
    }
    fn put(temp: &Path, value: &Value) {
        fs::write(temp.join("state.json"), serde_json::to_vec(value).unwrap()).unwrap()
    }
    #[test]
    fn wal_bootstrap_requires_twelve_exact_native_noops() {
        let mut records = (0..12)
            .map(|i| (format!("greptimedb_wal_topic_{i}"), WAL_NO_OP.to_owned()))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert!(wal_noops(&records));
        records.insert(
            "greptimedb_wal_topic_3".into(),
            "0 key={application-entry} value-bytes=25891".into(),
        );
        assert!(!wal_noops(&records));
        records.remove("greptimedb_wal_topic_3");
        assert!(!wal_noops(&records));
        records.insert("greptimedb_wal_topic_3".into(), String::new());
        assert!(!wal_noops(&records));
    }
    #[test]
    fn projected_disk_cutpoint_recovery_and_replacement_refusal() {
        let _serial = ENVIRONMENT.lock().unwrap();
        let (temp, before) = fixture();
        let _environment = environment(temp.path());
        let mut original = state(temp.path());
        original["original"] = before.clone();
        original["original_volume"] = original["volume"].clone();
        original["fail_volume_remove"] = json!(true);
        put(temp.path(), &original);
        let lab = Lab::new(&json!({"root":temp.path(),"project":"greptime-telemetry"})).unwrap();
        let volume = lab
            .execute(&json!({"action":"volume","service":"data0","before":before}))
            .unwrap();
        assert!(lab.execute(&json!({"action":"remove-volume","case":"disk","service":"data0","before":before,"before_volume":volume})).is_err());
        assert!(state(temp.path())["container"].is_null());
        let mut partial = state(temp.path());
        partial["fail_volume_remove"] = json!(false);
        put(temp.path(), &partial);
        let recreated = lab
            .execute(
                &json!({"action":"restore-victim","case":"disk","service":"data0","before":before}),
            )
            .unwrap();
        assert_eq!(recreated["id"], "b".repeat(64));
        assert_eq!(
            lab.execute(
                &json!({"action":"restore-victim","case":"disk","service":"data0","before":before})
            )
            .unwrap(),
            recreated
        );
        let mut changed = state(temp.path());
        changed["container"]["id"] = json!("c".repeat(64));
        put(temp.path(), &changed);
        assert!(
            lab.execute(
                &json!({"action":"restore-victim","case":"disk","service":"data0","before":before})
            )
            .is_err()
        );
    }
    #[test]
    fn unnamed_bind_and_tmpfs_mounts_preserve_named_volume_admission() {
        let (temp, mut row) = fixture();
        row["mounts"].as_array_mut().unwrap().extend([
            json!({"name":"","destination":"/config/data0.toml","rw":false,"kind":"bind"}),
            json!({"name":"","destination":"/tmp","rw":true,"kind":"tmpfs"}),
        ]);
        let request = json!({"container":row,"before":row,"root":temp.path(),"project":"greptime-telemetry","service":"data0"});
        assert_eq!(admit("container", &request).unwrap(), row);
        let mut volume = request.clone();
        volume["volume"] = state(temp.path())["volume"].clone();
        assert!(admit("volume", &volume).is_ok());
        volume["container"]["mounts"][0]["name"] = json!("");
        assert!(admit("volume", &volume).is_err());
    }
    #[test]
    fn replacement_image_mismatch_refuses_before_sealing() {
        let _serial = ENVIRONMENT.lock().unwrap();
        let (temp, before) = fixture();
        let _environment = environment(temp.path());
        let mut original = state(temp.path());
        original["original"] = before.clone();
        original["original_volume"] = original["volume"].clone();
        original["factory_image"] = json!(format!("sha256:{}", "2".repeat(64)));
        put(temp.path(), &original);
        let lab = Lab::new(&json!({"root":temp.path(),"project":"greptime-telemetry"})).unwrap();
        let volume = lab
            .execute(&json!({"action":"volume","service":"data0","before":before}))
            .unwrap();
        lab.execute(&json!({"action":"remove-volume","case":"disk","service":"data0","before":before,"before_volume":volume})).unwrap();
        let error = lab
            .execute(
                &json!({"action":"restore-victim","case":"disk","service":"data0","before":before}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("Replacement image differs"));
        assert!(
            lab.load_receipt(&lab.factory_path("data0").unwrap())
                .unwrap()["recovered"]
                .is_null()
        );
    }
    #[test]
    fn foreign_checkout_refuses_before_mutation() {
        let _serial = ENVIRONMENT.lock().unwrap();
        let (temp, _) = fixture();
        let _environment = environment(temp.path());
        let mut foreign = state(temp.path());
        foreign["container"]["root"] = json!("/foreign-checkout");
        put(temp.path(), &foreign);
        assert!(Lab::new(&json!({"root":temp.path(),"project":"greptime-telemetry"})).is_err());
        let calls = fs::read_to_string(temp.path().join("calls.jsonl")).unwrap();
        for line in calls.lines() {
            let args: Value = serde_json::from_str(line).unwrap();
            assert!(!["compose", "rm", "start"].contains(&args[4].as_str().unwrap()));
        }
    }
}
