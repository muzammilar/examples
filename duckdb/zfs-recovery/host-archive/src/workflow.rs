//! One host archive attempt. Guest replay/fencing policy remains in the C++ oracle.
use crate::{Request, process};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const PROJECT: &str = "duckdb-zfs-recovery";
const IMAGE: &str = "duckdb-zfs-archive-controller:dev";
// Project at the Docker CLI boundary, before command stdout is persisted. Never
// capture Env, arbitrary labels, commands, State.Error or health probe logs from
// a container whose ownership has not yet been admitted by the C++ checker.
const CONTAINER_INSPECT: &str = r#"[{"Id":{{json .Id}},"Name":{{json .Name}},"Image":{{json .Image}},"Config":{"Labels":{"com.docker.compose.project":{{json (index .Config.Labels "com.docker.compose.project")}},"com.docker.compose.project.working_dir":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"com.docker.compose.service":{{json (index .Config.Labels "com.docker.compose.service")}}}},"Mounts":[{{ $comma := false }}{{range .Mounts}}{{if eq .Destination "/state"}}{{if $comma}},{{end}}{{ $comma = true }}{"Type":{{json .Type}},"Name":{{json (index . "Name")}},"Source":{{json .Source}},"Driver":{{json (index . "Driver")}},"Destination":{{json .Destination}},"RW":{{json .RW}}}{{end}}{{end}}],"HostConfig":{"NanoCpus":{{json .HostConfig.NanoCpus}},"Memory":{{json .HostConfig.Memory}},"MemorySwap":{{json .HostConfig.MemorySwap}}},"State":{"Running":{{json .State.Running}},"Pid":{{json .State.Pid}},"StartedAt":{{json .State.StartedAt}},"ExitCode":{{json .State.ExitCode}},"Health":{"Status":{{with (index .State "Health")}}{{json (index . "Status")}}{{else}}null{{end}}}}}]"#;

pub const AUDIT_FILES: &[&str] = &[
    "CMakeLists.txt",
    "availability.cpp",
    "history.cpp",
    "history.hpp",
    "journal.cpp",
    "journal.hpp",
    "main.cpp",
    "resource_summary.cpp",
    "retirement.cpp",
    "runtime_admission.cpp",
    "suite_completion.cpp",
    "prelaunch.cpp",
    "prelaunch.hpp",
    "prelaunch-case.json",
    "prelaunch-case.hpp.in",
];
pub fn unique_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub fn invalid(message: impl ToString) -> io::Error {
    io::Error::other(message.to_string())
}
pub fn physical(path: &Path, directory: bool) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid("Expected normalized absolute archive path"));
    }
    for parent in path.ancestors() {
        if fs::symlink_metadata(parent)?.file_type().is_symlink() {
            return Err(invalid("Linked archive ancestry"));
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(invalid("Unexpected archive path type"));
    }
    Ok(())
}
pub fn digest(path: &Path) -> io::Result<String> {
    physical(path, false)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(invalid("Expected regular proof file"));
    }
    let mut remaining = before.len();
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 65536];
    while remaining > 0 {
        let count = file.read(&mut buffer[..remaining.min(65536) as usize])?;
        if count == 0 {
            return Err(invalid("Proof file truncated while hashing"));
        }
        sha.update(&buffer[..count]);
        remaining -= count as u64;
    }
    let stamp = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if stamp(&before) != stamp(&file.metadata()?)
        || stamp(&before) != stamp(&fs::symlink_metadata(path)?)
    {
        return Err(invalid("Proof file changed while hashing"));
    }
    Ok(format!("{:x}", sha.finalize()))
}

pub fn source_digest(root: &Path) -> io::Result<String> {
    let mut material = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/process.rs",
        "src/workflow.rs",
        "src/prelaunch.rs",
        "src/prelaunch-case.json",
    ] {
        material += &format!(
            "{name}:{}\n",
            digest(&root.join("host-archive").join(name))?
        );
    }
    Ok(format!("{:x}", Sha256::digest(material)))
}
fn text<'a>(v: &'a Value, k: &str) -> io::Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Missing archive string {k}")))
}
fn state(v: &Value) -> io::Result<Value> {
    Ok(
        json!({"id":text(v,"Id")?,"image":text(v,"Image")?,"state":v.get("State").ok_or_else(||invalid("Missing container state"))?,"cpus":v["HostConfig"]["NanoCpus"].as_u64().ok_or_else(||invalid("Invalid VM CPU limit"))? as f64/1e9,"memory_limit_bytes":v["HostConfig"]["Memory"],"swap_limit_bytes":v["HostConfig"]["MemorySwap"]}),
    )
}
fn running(v: &Value) -> io::Result<bool> {
    v["State"]["Running"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid container running flag"))
}
fn id(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn suffix(v: &str, prefix: &str) -> bool {
    v.strip_prefix(prefix).is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}
fn save(path: &Path, value: &Value) -> io::Result<()> {
    physical(
        path.parent().ok_or_else(|| invalid("No evidence parent"))?,
        true,
    )?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    File::open(path.parent().unwrap())?.sync_all()
}
/// A durable admission fence exists before the first subprocess. A crashed or
/// unresolved supervisor leaves it for manual diagnosis; a successor cannot
/// infer absence of effects from the controller's exit status.
pub struct SessionLease {
    path: PathBuf,
    receipt: Value,
    retained: bool,
}
impl SessionLease {
    pub fn new(root: &Path, case: &Path, request: &Request) -> io::Result<Self> {
        physical(root, true)?;
        physical(case, true)?;
        if root != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            || !case.starts_with(root.join("results"))
        {
            return Err(invalid("Expected owned host archive session"));
        }
        Self::create(root, case, request)
    }
    pub fn run(&mut self, session: &mut Session) -> io::Result<()> {
        let outcome = session.run();
        if let Err(error) = &outcome {
            // A fenced local Docker CLI does not settle a remote launch/stop.
            // Keep admission closed on every post-intent error, even if later
            // observations suggest closure; diagnosis must use retained evidence.
            self.retained |= session.launch_attempted;
            session.preserve_error(error);
        }
        outcome
    }
    fn create(root: &Path, case: &Path, request: &Request) -> io::Result<Self> {
        let path = root.join("results/host-archive-session.json");
        let receipt = json!({"controller_pid":std::process::id(),"case":case,"nonce":request.launch_name,"source_sha256":env!("HOST_ARCHIVE_SOURCE_SHA256"),"binary_sha256":request.host_binary_sha256,"audit_source_sha256":request.audit_source_sha256,"audit_binary_sha256":request.audit_binary_sha256});
        save(&path, &receipt)?;
        Ok(Self {
            path,
            receipt,
            retained: false,
        })
    }
}
impl Drop for SessionLease {
    fn drop(&mut self) {
        if self.retained || process::fencing_failed() || std::thread::panicking() {
            return;
        }
        let outcome = (|| -> io::Result<()> {
            physical(&self.path, false)?;
            let current: Value = serde_json::from_slice(&fs::read(&self.path)?)?;
            if current != self.receipt {
                return Err(invalid("Archive session marker changed"));
            }
            fs::remove_file(&self.path)?;
            File::open(self.path.parent().unwrap())?.sync_all()
        })();
        if let Err(error) = outcome {
            eprintln!("Archive session fence release failed: {error}");
        }
    }
}
fn closed_controller(started: &Value, stopped: &Value, final_state: &Value) -> io::Result<()> {
    let id = text(started, "id")?;
    let image = text(started, "image")?;
    let began = started["state"]["StartedAt"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Missing original controller epoch"))?;
    if !image.starts_with("sha256:") || !self::id(&image[7..]) || began.contains('\0') {
        return Err(invalid("Invalid original controller epoch/image"));
    }
    if !self::id(id)
        || text(stopped, "id")? != id
        || text(final_state, "id")? != id
        || started["image"] != stopped["image"]
        || started["image"] != final_state["image"]
        || started["state"]["StartedAt"] != stopped["state"]["StartedAt"]
        || started["state"]["StartedAt"] != final_state["state"]["StartedAt"]
        || stopped["state"]["Running"] != false
        || final_state["state"]["Running"] != false
        || stopped["state"]["Pid"] != 0
        || final_state["state"]["Pid"] != 0
    {
        return Err(invalid(
            "Archive controller closure is not one stopped incarnation",
        ));
    }
    Ok(())
}
pub fn replay_host(root: &Path, case: &Path) -> io::Result<Value> {
    physical(root, true)?;
    physical(case, true)?;
    if root != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        || !case.starts_with(root.join("results"))
        || source_digest(root)? != env!("HOST_ARCHIVE_SOURCE_SHA256")
    {
        return Err(invalid(
            "Expected current source and owned archived host case",
        ));
    }
    let read_json = |name: &str| -> io::Result<Value> {
        let path = case.join(name);
        physical(&path, false)?;
        let mut data = Vec::new();
        File::open(path)?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut data)?;
        if data.len() > 4 * 1024 * 1024 {
            return Err(invalid("Oversized host receipt"));
        }
        serde_json::from_slice(&data).map_err(invalid)
    };
    let started = read_json("controller-started.json")?;
    let stopped = read_json("controller-stopped.json")?;
    let final_state = read_json("controller-final.json")?;
    closed_controller(&started, &stopped, &final_state)?;
    let result = case.join("result.json");
    let failure = case.join("failure.json");
    let passed = if result.exists() {
        if failure.exists()
            || read_json("result.json")? != json!({"passed":true})
            || stopped["state"]["ExitCode"] != 0
            || final_state["state"]["ExitCode"] != 0
        {
            return Err(invalid("Conflicting archived host disposition"));
        }
        true
    } else {
        let error = read_json("failure.json")?;
        if error["passed"] != false || error["error"].as_str().is_none_or(str::is_empty) {
            return Err(invalid("Missing retained host failure"));
        }
        false
    };
    Ok(
        json!({"passed":passed,"scope":"Read-only historical host receipts; no new body, fence or teardown authorization.","source_sha256":env!("HOST_ARCHIVE_SOURCE_SHA256")}),
    )
}
pub fn preparation_error(root: &Path, case: &Path, error: &io::Error) {
    if root == Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        && case.starts_with(root.join("results"))
        && suffix(
            case.file_name().and_then(|v| v.to_str()).unwrap_or(""),
            "archive-controller-",
        )
        && physical(case, true).is_ok()
        && !case.join("failure.json").exists()
    {
        let _ = save(
            &case.join("failure.json"),
            &json!({"passed":false,"error":error.to_string()}),
        );
    }
}
fn check_epoch(current: &Value, expected: Option<&(Value, Value)>) -> io::Result<()> {
    let Some((image, started)) = expected else {
        return Err(invalid("Missing admitted archive incarnation"));
    };
    if &current["Image"] != image || &current["State"]["StartedAt"] != started {
        return Err(invalid(
            "Archive controller incarnation changed before final cleanup",
        ));
    }
    Ok(())
}
fn append_error(primary: &mut Option<io::Error>, note: String) {
    *primary = Some(match primary.take() {
        Some(error) => io::Error::new(error.kind(), format!("{error}; {note}")),
        None => invalid(note),
    });
}
pub struct Session {
    root: PathBuf,
    case: PathBuf,
    request: Request,
    env: BTreeMap<String, String>,
    docker: PathBuf,
    endpoint: String,
    commands: usize,
    cleanup: bool,
    compose_sources: Vec<(PathBuf, String)>,
    launch_attempted: bool,
    sealed_tools: Option<Value>,
}
impl Session {
    pub fn new(root: PathBuf, case: PathBuf, request: Request) -> io::Result<Self> {
        Self::new_kind(root, case, request, "archive-controller-")
    }
    fn new_prelaunch(root: PathBuf, case: PathBuf, request: Request) -> io::Result<Self> {
        Self::new_kind(root, case, request, "prelaunch-management-")
    }
    fn new_kind(root: PathBuf, case: PathBuf, request: Request, prefix: &str) -> io::Result<Self> {
        physical(&root, true)?;
        physical(&case, true)?;
        if root != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            || !case.starts_with(root.join("results"))
            || !suffix(
                case.file_name().and_then(|v| v.to_str()).unwrap_or(""),
                prefix,
            )
            || fs::read_dir(&case)?.next().is_some()
        {
            return Err(invalid(
                "Expected fresh archive case under this exact checkout's results",
            ));
        }
        if !suffix(&request.launch_name, "duckdb-zfs-recovery-archive-")
            || !matches!(request.archive_runtime.as_str(), "python" | "cpp")
            || !matches!(request.boot_profile.as_str(), "native" | "legacy")
        {
            return Err(invalid("Invalid archive runtime/launch selection"));
        }
        let docker = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join("docker"))
            .find(|p| p.is_file())
            .ok_or_else(|| invalid("Docker CLI unavailable"))?
            .canonicalize()?;
        let mut env = BTreeMap::new();
        for key in [
            "PATH",
            "LANG",
            "LC_ALL",
            "DISK_GIB",
            "ROWS",
            "CUSTOMERS",
            "BATCH_ROWS",
            "CLIENTS",
            "BATCH_DELAY_MS",
            "HISTORY_RUNTIME",
            "LOCAL_UID",
            "LOCAL_GID",
        ] {
            if let Ok(v) = std::env::var(key) {
                env.insert(key.into(), v);
            }
        }
        env.insert(
            "DUCKLAB_HOST_ARCHIVE_SESSION_NONCE".into(),
            request.launch_name.clone(),
        );
        env.insert("ARCHIVE_RUNTIME".into(), request.archive_runtime.clone());
        env.insert(
            "RESULTS_DIR".into(),
            case.parent()
                .unwrap()
                .strip_prefix(&root)
                .map_err(invalid)?
                .to_str()
                .ok_or_else(|| invalid("NonUTF8 results path"))?
                .into(),
        );
        fs::create_dir(case.join("commands"))?;
        let mut s = Self {
            root,
            case,
            request,
            env,
            docker,
            endpoint: String::new(),
            commands: 0,
            cleanup: false,
            compose_sources: Vec::new(),
            launch_attempted: false,
            sealed_tools: None,
        };
        s.pin()?;
        let audit = s
            .root
            .join(".build/recovery-audit/ducklab-history")
            .to_string_lossy()
            .into_owned();
        let receipt = s.raw(
            vec![audit, "source-sha256".into()],
            &BTreeMap::new(),
            b"",
            Duration::from_secs(15),
        )?;
        if String::from_utf8_lossy(&receipt.stdout).trim() != s.request.audit_source_sha256
            || !receipt.stderr.is_empty()
        {
            return Err(invalid(
                "Compiled C++ authority does not match its exact source roster",
            ));
        }
        let endpoint = if let Ok(value) = std::env::var("DUCKLAB_DOCKER_HOST") {
            value
        } else if let Ok(value) = std::env::var("DOCKER_HOST") {
            value
        } else {
            // Context inspection is local metadata only. No daemon command is
            // permitted until its endpoint has been restricted to a Unix socket.
            let context_env = std::env::vars()
                .filter(|(k, _)| {
                    matches!(
                        k.as_str(),
                        "PATH" | "HOME" | "DOCKER_CONTEXT" | "DOCKER_CONFIG"
                    )
                })
                .collect();
            let result = s.raw(
                vec![
                    s.docker.to_string_lossy().into_owned(),
                    "context".into(),
                    "inspect".into(),
                ],
                &context_env,
                b"",
                Duration::from_secs(15),
            )?;
            let rows: Value = serde_json::from_slice(&result.stdout)?;
            rows.as_array()
                .filter(|r| r.len() == 1)
                .and_then(|r| r[0]["Endpoints"]["docker"]["Host"].as_str())
                .ok_or_else(|| invalid("No unique local Docker context endpoint"))?
                .to_string()
        };
        let socket = endpoint.strip_prefix("unix://").ok_or_else(|| {
            invalid("Archive host requires an explicit local Unix Docker endpoint")
        })?;
        let path = Path::new(socket);
        if !path.is_absolute()
            || path
                .components()
                .any(|p| matches!(p, Component::CurDir | Component::ParentDir))
            || !fs::metadata(path)?.file_type().is_socket()
        {
            return Err(invalid("Expected existing local Docker Unix socket"));
        }
        s.endpoint = endpoint;
        let config = s.case.join("docker-config");
        fs::create_dir(&config)?;
        let plugins = Path::new("/Applications/Docker.app/Contents/Resources/cli-plugins");
        let mut settings = json!({"auths":{}});
        if cfg!(target_os = "macos") && plugins.is_dir() {
            let trusted = plugins.canonicalize()?;
            settings["cliPluginsExtraDirs"] = json!([trusted]);
        }
        save(&config.join("config.json"), &settings)?;
        s.env.insert("DOCKER_HOST".into(), s.endpoint.clone());
        s.env.insert(
            "DOCKER_CONFIG".into(),
            config.to_string_lossy().into_owned(),
        );
        s.env
            .insert("HOME".into(), config.to_string_lossy().into_owned());
        s.env.insert("COMPOSE_PROJECT_NAME".into(), PROJECT.into());
        let mut files = vec![s.root.join("docker-compose.yml")];
        if s.request.boot_profile == "legacy" {
            files.push(s.root.join("deploy/compose.python.yml"));
        }
        for file in &files {
            physical(file, false)?;
            s.compose_sources.push((file.clone(), digest(file)?));
        }
        s.env.insert(
            "COMPOSE_FILE".into(),
            files
                .iter()
                .map(|p| p.to_str().unwrap())
                .collect::<Vec<_>>()
                .join(":"),
        );
        save(
            &s.case.join("transport.json"),
            &json!({"endpoint":s.endpoint,"config":config,"boot_profile":s.request.boot_profile,"archive_runtime":s.request.archive_runtime,"docker_cli":s.docker}),
        )?;
        Ok(s)
    }
    fn pin(&self) -> io::Result<()> {
        for (path, expected) in &self.compose_sources {
            if digest(path)? != *expected {
                return Err(invalid(
                    "Selected Compose source changed during archive session",
                ));
            }
        }
        if source_digest(&self.root)? != env!("HOST_ARCHIVE_SOURCE_SHA256")
            || digest(&std::env::current_exe()?)? != self.request.host_binary_sha256
            || digest(&self.root.join("scripts/production.py"))? != self.request.adapter_sha256
        {
            return Err(invalid("Host archive source/binary/adapter changed"));
        }
        let mut material = String::new();
        let mut seen = BTreeSet::new();
        for (name, expected) in &self.request.audit_sources {
            if name.contains('/')
                || name.contains('\\')
                || !seen.insert(name)
                || digest(&self.root.join("recovery-audit").join(name))? != *expected
            {
                return Err(invalid("Archive oracle sources changed"));
            }
            material += &format!("{name}:{expected}\n");
        }
        if format!("{:x}", Sha256::digest(material)) != self.request.audit_source_sha256
            || digest(&self.root.join(".build/recovery-audit/ducklab-history"))?
                != self.request.audit_binary_sha256
        {
            return Err(invalid("Archive oracle identity changed"));
        }
        Ok(())
    }
    fn raw(
        &mut self,
        argv: Vec<String>,
        env: &BTreeMap<String, String>,
        input: &[u8],
        timeout: Duration,
    ) -> io::Result<process::Output> {
        self.raw_mode(argv, env, input, timeout, false)
    }
    fn raw_mode(
        &mut self,
        argv: Vec<String>,
        env: &BTreeMap<String, String>,
        input: &[u8],
        timeout: Duration,
        merged: bool,
    ) -> io::Result<process::Output> {
        self.pin()?;
        physical(&self.case, true)?;
        physical(&self.case.join("commands"), true)?;
        let path = self
            .case
            .join("commands")
            .join(format!("{:05}", self.commands));
        self.commands += 1;
        let result = process::execute(&argv, env, input, &path, timeout, self.cleanup, merged);
        self.pin()?;
        let output = result?;
        if output.exit != 0 {
            return Err(invalid(format!(
                "Native command exit {}: {} {}",
                output.exit,
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .rev()
                    .take(3000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>(),
                String::from_utf8_lossy(&output.stdout)
                    .chars()
                    .rev()
                    .take(3000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            )));
        }
        Ok(output)
    }
    fn command(
        &mut self,
        argv: Vec<String>,
        input: &[u8],
        timeout: u64,
    ) -> io::Result<process::Output> {
        let env = self.env.clone();
        self.raw(argv, &env, input, Duration::from_secs(timeout))
    }
    fn docker_output(&mut self, args: &[&str], timeout: u64) -> io::Result<process::Output> {
        let config = self.env["DOCKER_CONFIG"].clone();
        let mut argv = vec![
            self.docker.to_string_lossy().into_owned(),
            "--host".into(),
            self.endpoint.clone(),
            "--config".into(),
            config,
        ];
        argv.extend(args.iter().map(|s| s.to_string()));
        let env = self.env.clone();
        self.raw_mode(
            argv,
            &env,
            b"",
            Duration::from_secs(timeout),
            args.first() == Some(&"logs"),
        )
    }
    fn docker(&mut self, args: &[&str], timeout: u64) -> io::Result<String> {
        String::from_utf8(self.docker_output(args, timeout)?.stdout)
            .map(|s| s.trim().to_string())
            .map_err(invalid)
    }
    fn compose(&mut self, args: &[&str], timeout: u64) -> io::Result<String> {
        let mut owned = vec![
            "compose".into(),
            "--env-file".into(),
            "/dev/null".into(),
            "--project-name".into(),
            PROJECT.into(),
            "--project-directory".into(),
            self.root.to_string_lossy().into_owned(),
            "--file".into(),
            self.root
                .join("docker-compose.yml")
                .to_string_lossy()
                .into_owned(),
        ];
        if self.request.boot_profile == "legacy" {
            owned.extend([
                "--file".into(),
                self.root
                    .join("deploy/compose.python.yml")
                    .to_string_lossy()
                    .into_owned(),
            ]);
        }
        owned.extend(["--profile".into(), "tools".into()]);
        owned.extend(args.iter().map(|s| s.to_string()));
        self.docker(
            &owned.iter().map(String::as_str).collect::<Vec<_>>(),
            timeout,
        )
    }
    fn audit(&mut self, mode: &str, input: &Value) -> io::Result<Value> {
        let path = self
            .root
            .join(".build/recovery-audit/ducklab-history")
            .to_string_lossy()
            .into_owned();
        let output = self.command(vec![path, mode.into()], &serde_json::to_vec(input)?, 120)?;
        serde_json::from_slice(&output.stdout).map_err(invalid)
    }
    fn inspect(&mut self, identity: &str, service: &str) -> io::Result<Value> {
        if !id(identity) {
            return Err(invalid("Expected immutable full container ID"));
        }
        let raw = self.docker(&["inspect", "--format", CONTAINER_INSPECT, identity], 30)?;
        let rows: Value = serde_json::from_str(&raw)?;
        let rows = rows
            .as_array()
            .filter(|r| r.len() == 1)
            .ok_or_else(|| invalid("Expected one container inspection"))?;
        let value=self.audit("runtime-admission",&json!({"mode":"owned-container","container":rows[0],"project":PROJECT,"root":self.root,"cwd":self.root}))?;
        if value["Id"] != identity
            || value["Config"]["Labels"]["com.docker.compose.service"] != service
        {
            return Err(invalid("Archive container ID/service changed"));
        }
        Ok(value)
    }
    fn launch_identity(
        &mut self,
        name: &str,
        service: &str,
        image: &Value,
    ) -> io::Result<Option<Value>> {
        let filter = format!("name=^/{name}$");
        let ids = self.docker(&["ps", "-aq", "--no-trunc", "--filter", &filter], 30)?;
        let ids: Vec<_> = ids.split_whitespace().collect();
        let mut request =
            json!({"mode":"launch","ids":ids,"name":name,"service":service,"image":image});
        if ids.len() == 1 {
            request["container"] = self.inspect(ids[0], service)?;
        }
        let value = self.audit("runtime-admission", &request)?;
        Ok((!value.is_null()).then_some(value))
    }
    fn wait_healthy(&mut self, identity: &str) -> io::Result<()> {
        let started = Instant::now();
        loop {
            let value = self.inspect(identity, "primary")?;
            if !running(&value)? {
                return Err(invalid("Owned guest exited during archive restart"));
            }
            if value["State"]["Health"]["Status"] == "healthy" {
                return Ok(());
            }
            if started.elapsed() > Duration::from_secs(900) {
                return Err(invalid("Owned guest health deadline exceeded"));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    fn verify_body(&mut self, log: &str, existing: &BTreeSet<PathBuf>) -> io::Result<Value> {
        let line = log.trim();
        if line.contains('\n')
            || line.contains('\r')
            || !suffix(line, "/results/archive-verification-")
        {
            return Err(invalid(
                "Expected exactly one owned archive path in controller log",
            ));
        }
        let archive = self
            .case
            .parent()
            .unwrap()
            .join(Path::new(line).file_name().unwrap());
        physical(&archive, true)?;
        if existing.contains(&archive) {
            return Err(invalid(
                "Archive controller reused a pre-existing body archive",
            ));
        }
        let result = archive.join("result.json");
        let before = digest(&result)?;
        let binary = self
            .root
            .join(".build/recovery-audit/ducklab-history")
            .to_string_lossy()
            .into_owned();
        let output = self.command(
            vec![
                binary,
                "replay-archive".into(),
                archive.to_string_lossy().into_owned(),
            ],
            b"",
            120,
        )?;
        let proof: Value = serde_json::from_slice(&output.stdout)?;
        if proof
            != json!({"passed":true,"scope":"Offline replay only; no native fencing, fixture registration or teardown authorization.","source_sha256":self.request.audit_source_sha256})
            || !output.stderr.is_empty()
            || digest(&result)? != before
        {
            return Err(invalid(
                "Archive oracle did not return exact stable body proof",
            ));
        }
        Ok(json!({"archive":archive,"archive_result_sha256":before,"oracle":proof}))
    }
    pub fn run(&mut self) -> io::Result<()> {
        save(
            &self.case.join("started.json"),
            &json!({"utc_ns":SystemTime::now().duration_since(UNIX_EPOCH).map_err(invalid)?.as_nanos() as u64}),
        )?;
        let service = if self.request.archive_runtime == "cpp" {
            "archive-controller"
        } else {
            "controller"
        };
        let tools = self.tools_image()?;
        let mut image = tools["id"].clone();
        if self.request.archive_runtime == "cpp" {
            let value = self.docker(
                &[
                    "image",
                    "ls",
                    "-q",
                    "--no-trunc",
                    "--filter",
                    &format!("reference={IMAGE}"),
                ],
                30,
            )?;
            if !value.starts_with("sha256:") || !id(&value[7..]) {
                return Err(invalid(
                    "Build owned guest archive-controller image before verification",
                ));
            }
            if self.docker(
                &[
                    "image",
                    "inspect",
                    "--format",
                    "{{index .Config.Labels \"examples.duckdb.archive-controller\"}}",
                    &value,
                ],
                30,
            )? != "true"
            {
                return Err(invalid("Refuse unowned guest archive-controller image"));
            }
            self.env
                .insert("DUCKLAB_ARCHIVE_IMAGE_REF".into(), value.clone());
            image = Value::String(value);
        }
        if self.request.archive_runtime == "cpp" {
            self.probe_image(image.as_str().unwrap())?;
        }
        self.env.insert(
            "DUCKLAB_ARCHIVE_PRODUCER_IMAGE".into(),
            image.as_str().unwrap().to_owned(),
        );
        let mut preflight = vec![
            self.request.python.clone(),
            self.root
                .join("scripts/production.py")
                .to_string_lossy()
                .into_owned(),
            "archive-session-preflight".into(),
            "--archive-service".into(),
            service.into(),
        ];
        if let Some(image) = image.as_str() {
            preflight.extend(["--archive-image".into(), image.into()]);
        }
        self.command(preflight, b"", 120)?;
        let existing = fs::read_dir(self.case.parent().unwrap())?
            .map(|p| p.map(|p| p.path()))
            .collect::<io::Result<BTreeSet<_>>>()?;
        let primary = self.compose(&["ps", "--all", "-q", "primary"], 30)?;
        let before = self.inspect(&primary, "primary")?;
        save(&self.case.join("primary-before.json"), &state(&before)?)?;
        if !running(&before)? {
            if before["State"]["Pid"] != 0 {
                return Err(invalid("Old QEMU process not fenced"));
            }
            self.docker(&["start", &primary], 60)?;
        }
        self.wait_healthy(&primary)?;
        let name = self.request.launch_name.clone();
        if self.launch_identity(&name, service, &image)?.is_some() {
            return Err(invalid("Archive launch name already exists"));
        }
        self.launch_attempted = true;
        save(
            &self.case.join("launch.json"),
            &json!({"name":name,"service":service,"image":image}),
        )?;
        let mut container: Option<String> = None;
        let mut epoch: Option<(Value, Value)> = None;
        let (mut started_receipt, mut stopped_receipt, mut final_receipt) = (None, None, None);
        let work = (|| -> io::Result<()> {
            let launched = self.compose(
                &[
                    "run",
                    "-d",
                    "--pull",
                    "never",
                    "--name",
                    &name,
                    "--entrypoint",
                    "/opt/venv/bin/python",
                    service,
                    "/opt/lab/app/archive_verify.py",
                ],
                60,
            )?;
            let value = self
                .launch_identity(&name, service, &image)?
                .ok_or_else(|| invalid("Archive controller disappeared after launch"))?;
            let identity = text(&value, "Id")?.to_string();
            container = Some(identity.clone());
            epoch = Some((value["Image"].clone(), value["State"]["StartedAt"].clone()));
            if !id(&launched) || launched != identity {
                return Err(invalid(
                    "Archive controller identity differs from Compose output",
                ));
            }
            let initial_image = value["Image"].clone();
            let initial_started = value["State"]["StartedAt"].clone();
            let snapshot = state(&value)?;
            save(&self.case.join("controller-started.json"), &snapshot)?;
            started_receipt = Some(snapshot);
            let started = Instant::now();
            loop {
                let current = self.inspect(&identity, service)?;
                if current["Image"] != initial_image
                    || current["State"]["StartedAt"] != initial_started
                {
                    return Err(invalid(
                        "Archive controller incarnation changed during observation",
                    ));
                }
                if !running(&current)? {
                    let snapshot = state(&current)?;
                    save(&self.case.join("controller-stopped.json"), &snapshot)?;
                    stopped_receipt = Some(snapshot);
                    if current["State"]["ExitCode"] != 0 {
                        return Err(invalid(
                            "Archive verification failed; native storage retained",
                        ));
                    }
                    break;
                }
                if started.elapsed() > Duration::from_secs(1800) {
                    return Err(invalid("Archive controller deadline exceeded"));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            Ok(())
        })();
        let mut original = work.err();
        self.cleanup = true;
        if original.is_some() {
            let message = original.as_ref().unwrap().to_string();
            if let Err(error) = save(
                &self.case.join("failure.json"),
                &json!({"passed":false,"error":message}),
            ) {
                append_error(
                    &mut original,
                    format!("Retaining original failure also failed: {error}"),
                );
            }
            if container.is_none() {
                match self.launch_identity(&name, service, &image) {
                    Ok(value) => {
                        // Preserve the admitted candidate BEFORE attempting projection/write.
                        if let Some(value) = &value {
                            match text(value, "Id") {
                                Ok(identity) => {
                                    container = Some(identity.into());
                                    epoch = Some((
                                        value["Image"].clone(),
                                        value["State"]["StartedAt"].clone(),
                                    ));
                                }
                                Err(error) => append_error(&mut original, error.to_string()),
                            }
                        }
                        let projection =
                            value.as_ref().map(state).transpose().and_then(|projected| {
                                save(
                                    &self.case.join("launch-reconciled.json"),
                                    &json!({"controller":projected}),
                                )
                            });
                        if let Err(error) = projection {
                            append_error(
                                &mut original,
                                format!("Launch reconciliation evidence failed: {error}"),
                            );
                        }
                    }
                    Err(error) => {
                        let note = error.to_string();
                        if let Err(saved) = save(
                            &self.case.join("launch-unresolved.json"),
                            &json!({"error":note}),
                        ) {
                            append_error(
                                &mut original,
                                format!("Retaining unresolved launch failed: {saved}"),
                            );
                        }
                        append_error(
                            &mut original,
                            format!("Launch reconciliation failed: {error}"),
                        );
                    }
                }
            }
        }
        let mut log = None;
        if let Some(identity) = container.as_ref() {
            let cleanup = (|| -> io::Result<()> {
                let current = self.inspect(identity, service)?;
                check_epoch(&current, epoch.as_ref())?;
                if running(&current)? {
                    self.docker(&["stop", "-t", "30", identity], 45)?;
                }
                let final_state = self.inspect(identity, service)?;
                check_epoch(&final_state, epoch.as_ref())?;
                let snapshot = state(&final_state)?;
                save(&self.case.join("controller-final.json"), &snapshot)?;
                final_receipt = Some(snapshot);
                if running(&final_state)? || final_state["State"]["Pid"] != 0 {
                    return Err(invalid("Archive controller stop unproven"));
                }
                let output = self.docker_output(&["logs", identity], 30)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(self.case.join("controller.log"))?;
                file.write_all(&output.stdout)?;
                file.sync_all()?;
                File::open(&self.case)?.sync_all()?;
                log = Some(String::from_utf8(output.stdout).map_err(invalid)?);
                Ok(())
            })();
            if let Err(error) = cleanup {
                let _ = save(
                    &self.case.join("cleanup-failure.json"),
                    &json!({"error":error.to_string(),"original_error":original.as_ref().map(ToString::to_string)}),
                );
                append_error(&mut original, format!("Cleanup failed: {error}"));
            }
        }
        if let Some(error) = original {
            return Err(error);
        }
        self.cleanup = false;
        closed_controller(
            started_receipt
                .as_ref()
                .ok_or_else(|| invalid("Missing started receipt"))?,
            stopped_receipt
                .as_ref()
                .ok_or_else(|| invalid("Missing stopped receipt"))?,
            final_receipt
                .as_ref()
                .ok_or_else(|| invalid("Missing final receipt"))?,
        )?;
        let proof = self.verify_body(
            log.as_deref()
                .ok_or_else(|| invalid("Missing archive controller log"))?,
            &existing,
        )?;
        save(&self.case.join("archive-replay.json"), &proof)?;
        let before_remove = self.inspect(
            container
                .as_deref()
                .ok_or_else(|| invalid("Missing archive controller"))?,
            service,
        )?;
        check_epoch(&before_remove, epoch.as_ref())?;
        if running(&before_remove)? || before_remove["State"]["Pid"] != 0 {
            return Err(invalid("Archive controller restarted before removal"));
        }
        self.docker(
            &[
                "rm",
                container
                    .as_deref()
                    .ok_or_else(|| invalid("Missing archive controller"))?,
            ],
            60,
        )?;
        if process::interrupted() {
            return Err(invalid("Archive interrupted before success publication"));
        }
        save(&self.case.join("result.json"), &json!({"passed":true}))?;
        if process::interrupted() {
            return Err(invalid("Archive interrupted during success finalization"));
        }
        Ok(())
    }
    pub fn preserve_error(&self, error: &io::Error) {
        if !self.case.join("failure.json").exists() {
            let _ = save(
                &self.case.join("failure.json"),
                &json!({"passed":false,"error":error.to_string()}),
            );
        }
    }
}

pub fn owned_directories(root: &Path, path: &Path) -> io::Result<()> {
    physical(root, true)?;
    let relative = path.strip_prefix(root).map_err(invalid)?;
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid("Owned normalized directory required"));
    }
    let mut current = root.to_owned();
    for component in relative.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(_) => physical(&current, true)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                File::open(current.parent().unwrap())?.sync_all()?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
const VOLUME_INSPECT: &str = r#"{"Name":{{json .Name}},"CreatedAt":{{json .CreatedAt}},"Mountpoint":{{json .Mountpoint}},"Labels":{"com.docker.compose.project":{{json (index .Labels "com.docker.compose.project")}},"com.docker.compose.volume":{{json (index .Labels "com.docker.compose.volume")}}}}"#;
impl Session {
    fn expected_tools_sources(&self) -> io::Result<Value> {
        let expected = crate::prelaunch::info()["verification_helper_sha256"].clone();
        let mut actual = serde_json::Map::new();
        for name in expected
            .as_object()
            .ok_or_else(|| invalid("Reviewed helper pins missing"))?
            .keys()
        {
            actual.insert(
                name.clone(),
                json!(digest(&self.root.join("app").join(name))?),
            );
        }
        let actual = Value::Object(actual);
        if actual != expected {
            return Err(invalid(
                "Capture/helper source differs from reviewed verification pins",
            ));
        }
        Ok(actual)
    }
    fn probe_image(&mut self, image: &str) -> io::Result<Value> {
        if !image.strip_prefix("sha256:").is_some_and(id) {
            return Err(invalid("Full immutable tools image ID required"));
        }
        let expected = self.expected_tools_sources()?;
        let token = unique_id()?;
        let name = format!("{PROJECT}-capture-probe-{token}");
        let selected = json!(image);
        if self
            .launch_identity(&name, "controller", &selected)?
            .is_some()
        {
            return Err(invalid("Reserved capture probe already exists"));
        }
        save(
            &self.case.join(format!("tools-probe-{token}-intent.json")),
            &json!({"name":name,"image":image,"expected_source_sha256":expected}),
        )?;
        let old_intent = self.launch_attempted;
        self.launch_attempted = true;
        let mut container = None;
        let mut epoch = None;
        let mut logs = None;
        let mut closed = false;
        let work = (|| -> io::Result<()> {
            let code = format!(
                "import hashlib,json,pathlib;p=pathlib.Path('/opt/lab/app');print(json.dumps({{n:hashlib.sha256((p/n).read_bytes()).hexdigest() for n in {}}}))",
                serde_json::to_string(&expected.as_object().unwrap().keys().collect::<Vec<_>>())?
            );
            let launched = self.docker(
                &[
                    "run",
                    "-d",
                    "--pull",
                    "never",
                    "--name",
                    &name,
                    "--network",
                    "none",
                    "--cpus",
                    "2",
                    "--memory",
                    "1g",
                    "--memory-swap",
                    "1g",
                    "--label",
                    &format!("com.docker.compose.project={PROJECT}"),
                    "--label",
                    &format!(
                        "com.docker.compose.project.working_dir={}",
                        self.root.display()
                    ),
                    "--label",
                    "com.docker.compose.service=controller",
                    "--entrypoint",
                    "/opt/venv/bin/python",
                    image,
                    "-c",
                    &code,
                ],
                60,
            )?;
            let value = self
                .launch_identity(&name, "controller", &selected)?
                .ok_or_else(|| invalid("Capture source probe disappeared after launch"))?;
            let identity = text(&value, "Id")?.to_owned();
            container = Some(identity.clone());
            epoch = Some((value["Image"].clone(), value["State"]["StartedAt"].clone()));
            if !id(&launched) || launched != identity {
                return Err(invalid("Image probe differs from Docker launch ID"));
            }
            let until = Instant::now() + Duration::from_secs(60);
            loop {
                let current = self.inspect(&identity, "controller")?;
                check_epoch(&current, epoch.as_ref())?;
                if !running(&current)? {
                    if current["State"]["ExitCode"] != 0 {
                        return Err(invalid("Capture source probe failed"));
                    }
                    break;
                }
                if Instant::now() >= until {
                    return Err(invalid("Capture source probe deadline exceeded"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        })();
        let mut error = work.err();
        self.cleanup = true;
        if container.is_none() {
            match self.launch_identity(&name, "controller", &selected) {
                Ok(Some(value)) => {
                    container = Some(text(&value, "Id")?.to_owned());
                    epoch = Some((value["Image"].clone(), value["State"]["StartedAt"].clone()));
                }
                Ok(None) => {
                    closed = true;
                }
                Err(failure) => append_error(
                    &mut error,
                    format!("Probe launch reconciliation failed: {failure}"),
                ),
            }
        }
        if let Some(identity) = &container {
            let cleanup = (|| -> io::Result<()> {
                let current = self.inspect(identity, "controller")?;
                check_epoch(&current, epoch.as_ref())?;
                if running(&current)? {
                    self.docker(&["stop", "-t", "5", identity], 15)?;
                }
                let current = self.inspect(identity, "controller")?;
                check_epoch(&current, epoch.as_ref())?;
                if running(&current)? || current["State"]["Pid"] != 0 {
                    return Err(invalid("Image probe stop unproven"));
                }
                let output = self.docker_output(&["logs", identity], 30)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(self.case.join(format!("tools-probe-{token}.log")))?;
                file.write_all(&output.stdout)?;
                file.sync_all()?;
                logs = Some(output.stdout);
                let before_remove = self.inspect(identity, "controller")?;
                check_epoch(&before_remove, epoch.as_ref())?;
                if running(&before_remove)? || before_remove["State"]["Pid"] != 0 {
                    return Err(invalid("Image probe restarted before removal"));
                }
                self.docker(&["rm", identity], 30)?;
                closed = true;
                Ok(())
            })();
            if let Err(failure) = cleanup {
                append_error(&mut error, format!("Probe cleanup failed: {failure}"));
            }
        }
        self.cleanup = false;
        if closed {
            self.launch_attempted = old_intent;
        }
        if let Some(error) = error {
            return Err(error);
        }
        let actual: Value =
            serde_json::from_slice(&logs.ok_or_else(|| invalid("Source probe logs missing"))?)
                .map_err(invalid)?;
        if actual != expected || self.expected_tools_sources()? != expected {
            return Err(invalid("Actual immutable tools image source hashes differ"));
        }
        let value = json!({"id":image,"source_sha256":expected});
        save(
            &self.case.join(format!("tools-probe-{token}-proof.json")),
            &value,
        )?;
        Ok(value)
    }
    fn tools_image(&mut self) -> io::Result<Value> {
        if let Some(value) = &self.sealed_tools {
            if value["source_sha256"] != self.expected_tools_sources()? {
                return Err(invalid("Sealed tools sources changed"));
            }
            return Ok(value.clone());
        }
        let pins = crate::prelaunch::info();
        let case = self.root.join(text(&pins, "case")?);
        let base = case.parent().unwrap().parent().unwrap();
        let candidate = base
            .join("prelaunch-dispositions")
            .join(case.file_name().unwrap())
            .join("candidate.json");
        let image = if candidate.exists() {
            physical(&candidate, false)?;
            let value: Value = serde_json::from_slice(&fs::read(&candidate)?).map_err(invalid)?;
            value["observations"]["tools_image"]["id"]
                .as_str()
                .ok_or_else(|| invalid("Candidate image pin missing"))?
                .to_owned()
        } else {
            self.docker(
                &[
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}}",
                    "duckdb-zfs-recovery-tools:dev",
                ],
                30,
            )?
        };
        let value = self.probe_image(&image)?;
        self.env.insert("DUCKLAB_TOOLS_IMAGE_REF".into(), image);
        self.sealed_tools = Some(value.clone());
        Ok(value)
    }
    fn current_fixture(&mut self) -> io::Result<Value> {
        let mut rows = Vec::new();
        for role in ["primary", "standby"] {
            let raw = self.docker(
                &[
                    "volume",
                    "inspect",
                    "--format",
                    VOLUME_INSPECT,
                    &format!("{PROJECT}_{role}"),
                ],
                30,
            )?;
            rows.push(serde_json::from_str::<Value>(&raw).map_err(invalid)?);
        }
        let volumes = self.audit(
            "runtime-admission",
            &json!({"mode":"volumes","project":PROJECT,"volumes":rows}),
        )?;
        let mut owners = serde_json::Map::new();
        for role in ["primary", "standby"] {
            let identity = self.compose(&["ps", "--all", "-q", role], 30)?;
            let value = self.inspect(&identity, role)?;
            let state_mounts: Vec<_> = value["Mounts"]
                .as_array()
                .ok_or_else(|| invalid("Actual VM state mounts missing"))?
                .iter()
                .filter(|m| m["Destination"] == "/state")
                .collect();
            if value["Name"] != format!("/{PROJECT}-{role}-1") || state_mounts.len() != 1 {
                return Err(invalid("VM name/state mount roster differs"));
            }
            let mount = state_mounts[0];
            if mount["Type"] != "volume"
                || mount["Driver"] != "local"
                || mount["RW"] != true
                || mount["Name"] != volumes[role]["Name"]
                || mount["Source"] != volumes[role]["Mountpoint"]
            {
                return Err(invalid(
                    "Actual VM does not mount its registered fixture volume",
                ));
            }
            owners.insert(role.to_owned(),json!({"id":identity,"image":value["Image"],"started":value["State"]["StartedAt"],"running":value["State"]["Running"],"pid":value["State"]["Pid"]}));
        }
        if owners["primary"]["id"] == owners["standby"]["id"] {
            return Err(invalid("VM roles share one container"));
        }
        Ok(json!({"volumes":volumes,"owners":owners}))
    }
    fn guest_probe(&mut self, code: &str) -> io::Result<Value> {
        // The caller holds the session fence. Any ambiguous one-shot launch is
        // retained by manage_prelaunch rather than inferred absent from CLI exit.
        let raw = self.compose(
            &[
                "run",
                "--rm",
                "--pull",
                "never",
                "--entrypoint",
                "/opt/venv/bin/python",
                "controller",
                "-c",
                code,
            ],
            120,
        )?;
        serde_json::from_str(&raw).map_err(invalid)
    }
    fn collect_candidate(&mut self, source_archive: &str) -> io::Result<Value> {
        let tools = self.tools_image()?;
        let daemon = self.docker(&["info", "--format", "{{.ID}}"], 30)?;
        if daemon.is_empty() {
            return Err(invalid("Docker daemon identity missing"));
        }
        let frame = self.current_fixture()?;
        let volumes = frame["volumes"].clone();
        let pins = crate::prelaunch::info();
        let relative = text(&pins, "case")?;
        let name = Path::new(relative).file_name().unwrap().to_str().unwrap();
        let expected = format!("{PROJECT}-live-{name}");
        let ids = self.docker(
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("name=^/{expected}$"),
            ],
            30,
        )?;
        if !ids.is_empty() {
            return Err(invalid(
                "Exact live controller still exists; prelaunch absence unproven",
            ));
        }
        let primary = self.compose(&["ps", "--all", "-q", "primary"], 30)?;
        let before = self.inspect(&primary, "primary")?;
        let old_primary = if !running(&before)? {
            if before["State"]["Pid"] != 0 {
                return Err(invalid("Stopped primary has unproven Docker PID"));
            }
            json!({"mode":"stopped-vm","id":primary,"running":false,"pid":0})
        } else {
            let probe=self.guest_probe("import sys,json;sys.path.insert(0,'/opt/lab/app');import archive_verify,lab;print(json.dumps({'main_pid':lab.ssh('primary','systemctl show ducklab.service -p MainPID --value'),'service':lab.ssh('primary','systemctl is-active ducklab.service || true'),'processes':archive_verify.native_processes('primary')}))")?;
            json!({"mode":"running-vm","id":primary,"running":true,"main_pid":probe["main_pid"],"service":probe["service"],"processes":{"healthy_proc_listing":probe["processes"]["healthy_proc_listing"],"helpers":probe["processes"]["helpers"],"servers":probe["processes"]["servers"]}})
        };
        let after = self.inspect(&primary, "primary")?;
        if before["Image"] != after["Image"]
            || before["State"]["StartedAt"] != after["State"]["StartedAt"]
            || before["State"]["Running"] != after["State"]["Running"]
            || self.current_fixture()? != frame
            || self.docker(&["info", "--format", "{{.ID}}"], 30)? != daemon
        {
            return Err(invalid(
                "Prelaunch fixture changed during independent observations",
            ));
        }
        let observed = json!({"source_archive":source_archive,"tools_image":tools,"endpoint":self.endpoint,"daemon_id":daemon,"fixture":volumes,"controller":{"name":expected,"all_ids":[],"lookup_exit_code":0,"lookup_complete":true,"daemon_id":daemon,"fixture":volumes},"old_primary":old_primary,"observed_utc_ns":SystemTime::now().duration_since(UNIX_EPOCH).map_err(invalid)?.as_nanos() as u64});
        let typed = serde_json::from_value(observed).map_err(invalid)?;
        crate::prelaunch::review(&self.root, &typed)
    }
    fn archive_snapshot(&self, archive: &Path) -> io::Result<BTreeMap<String, String>> {
        physical(archive, true)?;
        let mut files = BTreeMap::new();
        fn walk(root: &Path, path: &Path, out: &mut BTreeMap<String, String>) -> io::Result<()> {
            physical(path, true)?;
            for entry in fs::read_dir(path)? {
                let path = entry?.path();
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.is_dir() {
                    walk(root, &path, out)?;
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .map_err(invalid)?
                        .to_string_lossy()
                        .into_owned();
                    out.insert(relative, digest(&path)?);
                }
            }
            Ok(())
        }
        walk(&self.root, archive, &mut files)?;
        let result: Value =
            serde_json::from_slice(&fs::read(archive.join("result.json"))?).map_err(invalid)?;
        for name in result["history_sha256"]
            .as_object()
            .ok_or_else(|| invalid("Archive witness inventory missing"))?
            .keys()
        {
            let relative = Path::new(name);
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(invalid("Unowned archive witness path"));
            }
            let path = archive.parent().unwrap().join(relative);
            files.insert(
                path.strip_prefix(&self.root)
                    .map_err(invalid)?
                    .to_string_lossy()
                    .into_owned(),
                digest(&path)?,
            );
        }
        Ok(files)
    }
    fn body_replay(&mut self, archive: &Path) -> io::Result<Value> {
        let before = self.archive_snapshot(archive)?;
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(invalid)?
            .as_nanos() as u64;
        let program = self
            .root
            .join(".build/recovery-audit/ducklab-history")
            .to_string_lossy()
            .into_owned();
        let output = self.command(
            vec![
                program,
                "replay-archive".into(),
                archive.to_string_lossy().into_owned(),
            ],
            b"",
            120,
        )?;
        let reply: Value = serde_json::from_slice(&output.stdout).map_err(invalid)?;
        if reply
            != json!({"passed":true,"scope":"Offline replay only; no native fencing, fixture registration or teardown authorization.","source_sha256":self.request.audit_source_sha256})
            || !output.stderr.is_empty()
            || self.archive_snapshot(archive)? != before
        {
            return Err(invalid("Complete archive replay or input bytes changed"));
        }
        Ok(
            json!({"archive":archive.strip_prefix(&self.root).map_err(invalid)?.to_string_lossy(),"result_sha256":digest(&archive.join("result.json"))?,"source_sha256":self.request.audit_source_sha256,"binary_sha256":self.request.audit_binary_sha256,"reply":reply,"start_utc_ns":start,"end_utc_ns":SystemTime::now().duration_since(UNIX_EPOCH).map_err(invalid)?.as_nanos() as u64,"evidence_sha256":before}),
        )
    }
    fn runtime_now(&mut self, replay: &Value) -> io::Result<Value> {
        let tools = self.tools_image()?;
        let daemon = self.docker(&["info", "--format", "{{.ID}}"], 30)?;
        let frame = self.current_fixture()?;
        let volumes = frame["volumes"].clone();
        let fences=self.guest_probe("import sys,json;sys.path.insert(0,'/opt/lab/app');import archive_verify;print(json.dumps(archive_verify.fences()))")?;
        if self.current_fixture()? != frame
            || self.docker(&["info", "--format", "{{.ID}}"], 30)? != daemon
        {
            return Err(invalid(
                "Runtime identity changed during native fence observation",
            ));
        }
        Ok(
            json!({"owner":self.root,"endpoint":self.endpoint,"daemon_id":daemon,"volumes":volumes,"native_fences":fences,"observed_utc_ns":SystemTime::now().duration_since(UNIX_EPOCH).map_err(invalid)?.as_nanos() as u64,"collector_source_sha256":env!("HOST_ARCHIVE_SOURCE_SHA256"),"management_session":{"path":"results/host-archive-session.json","nonce":self.request.launch_name,"pid":std::process::id()},"archive_replay":replay,"tools_image":tools}),
        )
    }
    fn validate_disposition(&mut self, path: &Path, runtime: &Value) -> io::Result<Value> {
        let program = self
            .root
            .join(".build/recovery-audit/ducklab-history")
            .to_string_lossy()
            .into_owned();
        let output = self.command(
            vec![
                program,
                "validate-prelaunch".into(),
                self.root.to_string_lossy().into_owned(),
                path.to_string_lossy().into_owned(),
            ],
            &serde_json::to_vec(runtime)?,
            120,
        )?;
        serde_json::from_slice(&output.stdout).map_err(invalid)
    }
}
pub fn manage_prelaunch(
    root: &Path,
    action: &str,
    reference: &str,
    request: Request,
) -> io::Result<Value> {
    physical(root, true)?;
    let pins = crate::prelaunch::info();
    let case = text(&pins, "case")?;
    let case_id = Path::new(case).file_name().unwrap();
    let base = root
        .join(case)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let disposition = base.join("prelaunch-dispositions").join(case_id);
    owned_directories(root, &disposition)?;
    let evidence = base.join(format!("prelaunch-management-{}", unique_id()?));
    fs::create_dir(&evidence)?;
    File::open(&base)?.sync_all()?;
    let mut lease = SessionLease::new(root, &evidence, &request)?;
    let mut session = Session::new_prelaunch(root.to_owned(), evidence.clone(), request)?;
    let outcome = (|| -> io::Result<Value> {
        if action == "--prepare-prelaunch" {
            let snapshot = disposition.join("original-source");
            let archive = snapshot
                .strip_prefix(root)
                .map_err(invalid)?
                .to_str()
                .ok_or_else(|| invalid("Non UTF8 snapshot"))?;
            crate::prelaunch::preserve_sources(root, reference, archive)?;
            let value = session.collect_candidate(archive)?;
            save(&disposition.join("candidate.json"), &value)?;
            return Ok(value);
        }
        let candidate_path = disposition.join("candidate.json");
        physical(&candidate_path, false)?;
        let candidate: Value =
            serde_json::from_slice(&fs::read(&candidate_path)?).map_err(invalid)?;
        let observed =
            serde_json::from_value(candidate["observations"].clone()).map_err(invalid)?;
        if crate::prelaunch::review(root, &observed)? != candidate {
            return Err(invalid("Prelaunch candidate changed"));
        }
        let archive = if action == "--validate-prelaunch" {
            let final_path = root.join(reference);
            if final_path != disposition.join("final.json") {
                return Err(invalid("Only fixed prelaunch final path may be validated"));
            }
            physical(&final_path, false)?;
            let saved: Value = serde_json::from_slice(&fs::read(&final_path)?).map_err(invalid)?;
            root.join(
                saved["archive"]["path"]
                    .as_str()
                    .ok_or_else(|| invalid("Saved archive reference missing"))?,
            )
        } else {
            root.join(reference)
        };
        physical(&archive, true)?;
        if archive.parent() != Some(&base)
            || !suffix(
                archive.file_name().unwrap().to_str().unwrap_or(""),
                "archive-verification-",
            )
        {
            return Err(invalid("Owned same-fixture archive required"));
        }
        let replay = session.body_replay(&archive)?;
        let runtime = session.runtime_now(&replay)?;
        if action == "--validate-prelaunch" {
            return session.validate_disposition(&disposition.join("final.json"), &runtime);
        }
        let result_hash = digest(&archive.join("result.json"))?;
        let mut registrations = Vec::new();
        let mut hashes = BTreeMap::new();
        for entry in fs::read_dir(root.join("results"))? {
            let path = entry?.path();
            let name = path.file_name().unwrap().to_string_lossy();
            if !name.starts_with("fixture-registration-") || !name.ends_with(".json") {
                continue;
            }
            physical(&path, false)?;
            let value: Value = serde_json::from_slice(&fs::read(&path)?).map_err(invalid)?;
            if value["volumes"] == runtime["volumes"]
                && value["results_base"]
                    == base
                        .strip_prefix(root)
                        .map_err(invalid)?
                        .to_string_lossy()
                        .as_ref()
            {
                let relative = path
                    .strip_prefix(root)
                    .map_err(invalid)?
                    .to_string_lossy()
                    .into_owned();
                hashes.insert(relative.clone(), digest(&path)?);
                registrations.push(relative);
            }
        }
        if registrations.is_empty() {
            return Err(invalid("Pre-mutation fixture registration missing"));
        }
        registrations.sort();
        let relative = |p: &Path| {
            p.strip_prefix(root)
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(invalid)
        };
        let mut native_captures = BTreeMap::new();
        for entry in fs::read_dir(&archive)? {
            let path = entry?.path();
            let name = path.file_name().unwrap().to_string_lossy();
            if name.starts_with("native-ssh-") {
                physical(&path, false)?;
                native_captures.insert(relative(&path)?, digest(&path)?);
            }
        }
        if native_captures.is_empty() {
            return Err(invalid("Actual native SSH captures missing"));
        }
        let value = json!({"status":"failed-before-launch","passed":false,"owner":root,"case":pins["case"],"suite":pins["suite"],"candidate":{"path":relative(&candidate_path)?,"sha256":digest(&candidate_path)?},"archive":{"path":relative(&archive)?,"result_sha256":result_hash},"original_sha256":candidate["original_sha256"],"original_source_sha256":candidate["original_source_sha256"],"source_checkpoint":candidate["source_checkpoint"],"source_checkpoint_scope":candidate["source_checkpoint_scope"],"source_archive":candidate["observations"]["source_archive"],"disk_test_sha256":candidate["disk_test_sha256"],"intended_dataset_guid":candidate["intended_dataset_guid"],"registrations":registrations,"registration_sha256":hashes,"native_capture_sha256":native_captures,"tools_image":candidate["observations"]["tools_image"],"volumes":runtime["volumes"],"endpoint":runtime["endpoint"],"daemon_id":runtime["daemon_id"],"native_fences":runtime["native_fences"],"observed_utc_ns":runtime["observed_utc_ns"]});
        // Validate a private staged final receipt before publishing the fixed path.
        let staged = evidence.join("final-review.json");
        save(&staged, &value)?;
        // C++ validates content + fixed case; it must permit this owned staged
        // path for prepublication checks, while selection only uses final.json.
        session.validate_disposition(&staged, &runtime)?;
        save(&disposition.join("final.json"), &value)?;
        {
            let fresh = session.runtime_now(&replay)?;
            session.validate_disposition(&disposition.join("final.json"), &fresh)
        }
    })();
    if let Err(error) = &outcome {
        lease.retained = true;
        session.preserve_error(error);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, process::Command};
    fn python() -> String {
        let candidates = [
            std::env::var("PYTHON").unwrap_or_default(),
            "python3.13".into(),
            "python3".into(),
        ];
        for candidate in candidates {
            if candidate.is_empty() {
                continue;
            }
            if let Ok(output) = Command::new(&candidate)
                .args([
                    "-c",
                    "import sys;assert sys.version_info>=(3,11);print(sys.executable)",
                ])
                .output()
                && output.status.success()
            {
                return String::from_utf8(output.stdout).unwrap().trim().into();
            }
        }
        panic!("Offline body fixture requires example prerequisite Python3.11+")
    }
    fn specimen(scenario: &str) -> (tempfile::TempDir, Session) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let real = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        fs::create_dir(root.join("host-archive")).unwrap();
        fs::create_dir(root.join("host-archive/src")).unwrap();
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/process.rs",
            "src/workflow.rs",
            "src/prelaunch.rs",
            "src/prelaunch-case.json",
        ] {
            fs::copy(
                real.join("host-archive").join(name),
                root.join("host-archive").join(name),
            )
            .unwrap();
        }
        fs::create_dir(root.join("recovery-audit")).unwrap();
        let names = AUDIT_FILES;
        let mut audit_sources = Vec::new();
        let mut material = String::new();
        for &name in names {
            fs::copy(
                real.join("recovery-audit").join(name),
                root.join("recovery-audit").join(name),
            )
            .unwrap();
            let sum = digest(&root.join("recovery-audit").join(name)).unwrap();
            material += &format!("{name}:{sum}\n");
            audit_sources.push((name.into(), sum));
        }
        fs::create_dir_all(root.join(".build/recovery-audit")).unwrap();
        fs::hard_link(
            real.join(".build/recovery-audit/ducklab-history"),
            root.join(".build/recovery-audit/ducklab-history"),
        )
        .expect("build existing native authority first (make native-build)");
        fs::create_dir(root.join("scripts")).unwrap();
        fs::write(
            root.join("scripts/production.py"),
            "# projected guest-image source preflight, no Docker\n",
        )
        .unwrap();
        fs::write(root.join("docker-compose.yml"), "# projected compose\n").unwrap();
        let base = root.join("results/fixture");
        fs::create_dir_all(&base).unwrap();
        let py = python();
        let script = format!(
            "import sys,pathlib;sys.path[:0]=[{:?},{:?}];from test_production import NativeArchiveReplayTests;NativeArchiveReplayTests().fixture(pathlib.Path(sys.argv[1]))",
            real.join("scripts").to_str().unwrap(),
            real.join("tests").to_str().unwrap()
        );
        let output = Command::new(&py)
            .args(["-c", &script, base.to_str().unwrap()])
            .env("HISTORY_RUNTIME", "python")
            .env_remove("COMPOSE_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let case = base.join("archive-controller-0123456789abcdef0123456789abcdef");
        fs::create_dir(&case).unwrap();
        fs::create_dir(case.join("commands")).unwrap();
        fs::create_dir(case.join("docker-config")).unwrap();
        let docker = root.join("fake-docker");
        let script = format!(
            "#!{py}\nexpected_template={CONTAINER_INSPECT:?}\n{}",
            r#"import json,sys,pathlib
root=pathlib.Path(__file__).parent
state_path=root/'state.json'; state=json.loads(state_path.read_text()); args=sys.argv[1:]
assert args[:4]==['--host','unix:///projected.sock','--config',state['config']],args
args=args[4:]; action=args[0]
def write():state_path.write_text(json.dumps(state))
def container(role):
    identity='a'*64 if role=='primary' else 'b'*64
    running=True if role=='primary' else state['running']
    started='2026-11-29T00:00:00Z'
    image='sha256:'+'e'*64
    if role=='controller':
        state['inspections']+=1
        if (state['scenario']=='restart' and state['inspections']>1) or (state['scenario']=='late-restart' and state['inspections']>4):started='2026-11-29T00:00:01Z'
        if state['scenario']=='image-change' and state['inspections']>1:image='sha256:'+'f'*64
        if state['scenario'] not in ['lost','lost-write-error','lost-reconcile','lost-stop','wrong-id','empty-id','restart','image-change'] and state['inspections']>1:running=False;state['running']=False
    project='foreign-project' if role=='primary' and state['scenario']=='foreign-primary' else 'duckdb-zfs-recovery'
    value={'Id':identity,'Name':'/duckdb-zfs-recovery-primary-1' if role=='primary' else '/'+state['name'],'Image':image,'Config':{'Env':['FOREIGN_ENV_PRIVATE_SENTINEL'],'Cmd':['FOREIGN_COMMAND_PRIVATE_SENTINEL'],'Labels':{'com.docker.compose.project':project,'com.docker.compose.project.working_dir':str(root),'com.docker.compose.service':role,'foreign.private':'FOREIGN_LABEL_PRIVATE_SENTINEL'}},'HostConfig':{'NanoCpus':2000000000,'Memory':3221225472,'MemorySwap':3221225472},'State':{'Running':running,'StartedAt':started,'ExitCode':0,'Pid':123 if running else 0,'Error':'FOREIGN_STATE_PRIVATE_SENTINEL','Health':{'Status':'healthy','Log':[{'Output':'FOREIGN_HEALTH_PRIVATE_SENTINEL'}]}}}
    if role=='controller':del value['State']['Health']
    return value
if action=='compose':
    assert '--env-file' in args and args[args.index('--env-file')+1]=='/dev/null'
    if 'ps' in args:print('a'*64)
    elif 'run' in args:
        state['launched']=True;state['running']=True;state['name']=args[args.index('--name')+1]
        base=root/'results/fixture';archive=base/('archive-verification-'+'e'*32);(base/'archive').rename(archive)
        if state['scenario']=='bad-body':(archive/'live.csv').write_text('corrupt\n')
        if state['scenario']=='lost-write-error':(pathlib.Path(state['case'])/'launch-reconciled.json').mkdir()
        write()
        if state['scenario'].startswith('lost'):sys.exit(9)
        print('c'*64 if state['scenario']=='wrong-id' else '' if state['scenario']=='empty-id' else 'b'*64)
    else:raise RuntimeError(args)
elif action=='inspect':
    row=container('primary' if args[-1]=='a'*64 else 'controller')
    if len(args)!=2:
        assert args[1:3]==['--format',expected_template],args
        health=row['State'].get('Health')
        if health is None:assert 'with (index .State \"Health\")' in args[2]
        row={'Id':row['Id'],'Name':row['Name'],'Image':row['Image'],'Config':{'Labels':{k:row['Config']['Labels'][k] for k in ['com.docker.compose.project','com.docker.compose.project.working_dir','com.docker.compose.service']}},'HostConfig':row['HostConfig'],'State':{k:row['State'][k] for k in ['Running','Pid','StartedAt','ExitCode']}}
        row['State']['Health']={'Status':health.get('Status') if health else None}
    print(json.dumps([row]));write()
elif action=='ps':
    if state['launched'] and state['scenario']=='lost-reconcile':sys.exit(8)
    print('b'*64 if state['launched'] else '')
elif action=='stop':
    assert args[-1]=='b'*64
    if state['scenario']=='lost-stop':sys.exit(7)
    state['running']=False;state['stopped']=True;write()
elif action=='logs':
    line='/results/archive-verification-'+'e'*32
    print(line+'\n'+line if state['scenario']=='duplicate-log' else '/results/../foreign' if state['scenario']=='wrong-log' else line)
elif action=='rm':assert args[1]=='b'*64;state['removed']=True;write()
else:raise RuntimeError(args)
"#
        );
        fs::write(&docker, script).unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("state.json"),serde_json::to_vec(&json!({"scenario":scenario,"config":case.join("docker-config"),"case":case,"name":"","launched":false,"running":false,"stopped":false,"removed":false,"inspections":0})).unwrap()).unwrap();
        let request = Request {
            archive_runtime: "python".into(),
            boot_profile: "native".into(),
            launch_name: "duckdb-zfs-recovery-archive-ffffffffffffffffffffffffffffffff".into(),
            python: py,
            host_binary_sha256: digest(&std::env::current_exe().unwrap()).unwrap(),
            adapter_sha256: digest(&root.join("scripts/production.py")).unwrap(),
            audit_binary_sha256: digest(&root.join(".build/recovery-audit/ducklab-history"))
                .unwrap(),
            audit_source_sha256: format!("{:x}", Sha256::digest(material)),
            audit_sources,
        };
        let environment = [
            ("PATH".into(), std::env::var("PATH").unwrap()),
            (
                "DOCKER_CONFIG".into(),
                case.join("docker-config").to_str().unwrap().into(),
            ),
        ]
        .into();
        fs::create_dir_all(root.join("app")).unwrap();
        let expected = crate::prelaunch::info()["verification_helper_sha256"].clone();
        for name in expected.as_object().unwrap().keys() {
            fs::copy(real.join("app").join(name), root.join("app").join(name)).unwrap();
        }
        let session = Session {
            root,
            case,
            request,
            env: environment,
            docker,
            endpoint: "unix:///projected.sock".into(),
            commands: 0,
            cleanup: false,
            compose_sources: vec![],
            launch_attempted: false,
            sealed_tools: Some(
                json!({"id":format!("sha256:{}","e".repeat(64)),"source_sha256":expected}),
            ),
        };
        (temporary, session)
    }
    fn state_of(session: &Session) -> Value {
        serde_json::from_slice(&fs::read(session.root.join("state.json")).unwrap()).unwrap()
    }
    #[test]
    fn projected_normal_archive_uses_real_cpp_body_authority() {
        let (_dir, mut session) = specimen("success");
        let mut lease =
            SessionLease::create(&session.root, &session.case, &session.request).unwrap();
        lease.run(&mut session).unwrap();
        drop(lease);
        assert!(
            !session
                .root
                .join("results/host-archive-session.json")
                .exists()
        );
        assert_eq!(state_of(&session)["removed"], true);
        let started: Value = serde_json::from_slice(
            &fs::read(session.case.join("controller-started.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(started["state"]["Health"]["Status"], Value::Null);
        assert!(session.case.join("archive-replay.json").is_file());
        assert!(session.case.join("result.json").is_file());
    }
    #[test]
    fn foreign_compose_id_is_rejected_without_private_inspect_capture() {
        let (_dir, mut session) = specimen("foreign-primary");
        let mut lease =
            SessionLease::create(&session.root, &session.case, &session.request).unwrap();
        let error = lease.run(&mut session).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("container does not belong to this example"),
            "{error}"
        );
        drop(lease);
        assert_eq!(state_of(&session)["launched"], false);
        assert!(!session.case.join("result.json").exists());
        assert!(session.case.join("failure.json").is_file());
        fn check(directory: &Path) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    assert!(
                        !String::from_utf8_lossy(&bytes).contains("PRIVATE_SENTINEL"),
                        "private inspect content persisted at {}",
                        path.display()
                    );
                }
            }
        }
        check(&session.case);
    }
    #[test]
    fn contradictory_compose_ids_and_changed_incarnations_fail_with_cleanup() {
        for scenario in [
            "wrong-id",
            "empty-id",
            "restart",
            "image-change",
            "late-restart",
        ] {
            let (_dir, mut session) = specimen(scenario);
            let error = session.run().err().unwrap();
            session.preserve_error(&error);
            if scenario == "restart" || scenario == "image-change" {
                assert_eq!(state_of(&session)["stopped"], false);
                assert!(session.case.join("cleanup-failure.json").is_file());
            } else if scenario != "late-restart" {
                assert_eq!(state_of(&session)["stopped"], true, "{scenario}: {error}");
            }
            assert_eq!(state_of(&session)["removed"], false);
            assert!(!session.case.join("result.json").exists());
            assert!(session.case.join("failure.json").is_file());
        }
    }
    #[test]
    fn active_lease_retains_unresolved_remote_launch_and_stop() {
        for scenario in ["lost-reconcile", "lost-stop"] {
            let (_dir, mut session) = specimen(scenario);
            let mut lease =
                SessionLease::create(&session.root, &session.case, &session.request).unwrap();
            let error = lease.run(&mut session).unwrap_err();
            assert!(error.to_string().contains("exit 9"), "{scenario}: {error}");
            drop(lease);
            let marker = session.root.join("results/host-archive-session.json");
            assert!(marker.is_file(), "{scenario}");
            assert!(session.case.join("failure.json").is_file());
            assert!(!session.case.join("result.json").exists());
            assert_eq!(state_of(&session)["running"], true);
            assert_eq!(state_of(&session)["removed"], false);
            let command_count = session.commands;
            assert!(SessionLease::create(&session.root, &session.case, &session.request).is_err());
            assert_eq!(session.commands, command_count);
            // Exercise the normal Python successor gate with this actual retained
            // Rust marker; the Docker function must never be reached.
            let real = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let script = format!(
                "import sys,pathlib;sys.path[:0]=[{:?}];import production;production.ROOT=pathlib.Path(sys.argv[1]);production.subprocess.run=lambda *a,**k: (_ for _ in ()).throw(AssertionError('Docker called'));production.run(['docker','ps'])",
                real.join("scripts").to_str().unwrap()
            );
            let output = Command::new(python())
                .args(["-c", &script, session.root.to_str().unwrap()])
                .env_remove("COMPOSE_FILE")
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("active or unresolved"));
            assert!(marker.is_file());
        }
    }
    #[test]
    fn session_fence_excludes_successor_and_retains_uncertainty() {
        let (_dir, session) = specimen("success");
        let mut held =
            SessionLease::create(&session.root, &session.case, &session.request).unwrap();
        assert!(SessionLease::create(&session.root, &session.case, &session.request).is_err());
        held.retained = true;
        drop(held);
        assert!(
            session
                .root
                .join("results/host-archive-session.json")
                .is_file()
        );
        fs::remove_file(session.root.join("results/host-archive-session.json")).unwrap();
        drop(SessionLease::create(&session.root, &session.case, &session.request).unwrap());
        assert!(
            !session
                .root
                .join("results/host-archive-session.json")
                .exists()
        );
    }
    #[test]
    fn lost_response_and_failed_reconciliation_write_still_stop_known_candidate() {
        for scenario in ["lost", "lost-write-error"] {
            let (_dir, mut session) = specimen(scenario);
            let error = session.run().err().unwrap();
            assert!(error.to_string().contains("exit 9"), "{error}");
            assert_eq!(state_of(&session)["stopped"], true);
            assert!(session.case.join("controller-final.json").is_file());
            assert!(session.case.join("controller.log").is_file());
            assert!(!session.case.join("result.json").exists());
        }
    }
    #[test]
    fn wrong_or_duplicate_log_and_corrupt_body_never_remove_or_qualify() {
        for scenario in ["duplicate-log", "wrong-log", "bad-body"] {
            let (_dir, mut session) = specimen(scenario);
            let error = session.run().err().unwrap();
            session.preserve_error(&error);
            assert_eq!(state_of(&session)["removed"], false);
            assert!(!session.case.join("result.json").exists());
            assert!(session.case.join("failure.json").is_file());
        }
    }
}
