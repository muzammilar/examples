use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env,
    fs::File,
    io::{self, Read, Seek},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(180);
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub type Result<T> = io::Result<T>;

pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn install_interrupt_handler() -> Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only sets a lock-free atomic flag.
        if unsafe { libc::signal(signal, interrupt as *const () as libc::sighandler_t) }
            == libc::SIG_ERR
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn time(value: &str) -> Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).map_err(io::Error::other)
}

pub fn parse_json<T: serde::de::DeserializeOwned>(data: &str) -> Result<T> {
    serde_json::from_str(data).map_err(io::Error::other)
}

pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

fn read_output(mut file: File) -> Result<String> {
    file.rewind()?;
    let mut data = String::new();
    file.take(OUTPUT_LIMIT + 1).read_to_string(&mut data)?;
    if data.len() as u64 > OUTPUT_LIMIT {
        return Err(invalid("Docker output exceeds 4 MiB"));
    }
    Ok(data)
}

pub struct Docker {
    root: PathBuf,
    pub project: String,
    host: String,
    rows: u32,
}

impl Docker {
    pub fn new(root: &Path, project: String, host: String, rows: u32) -> Result<Self> {
        let is_slug = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        if project != "greptime-wal-bootstrap"
            && !project
                .strip_prefix("greptime-wal-bootstrap-")
                .is_some_and(is_slug)
        {
            return Err(invalid("Expected this example's Compose project name"));
        }
        if !host.strip_prefix("unix://").is_some_and(|path| {
            Path::new(path).is_absolute() && !path.chars().any(char::is_whitespace)
        }) {
            return Err(invalid(
                "WAL_DOCKER_HOST must select an absolute local Unix socket",
            ));
        }
        Ok(Self {
            root: root.canonicalize()?,
            project,
            host,
            rows,
        })
    }

    pub fn run(&self, compose: bool, args: &[&str], limit: Duration) -> Result<Output> {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(invalid("WAL controller interrupted"));
        }
        let mut command = Command::new("docker");
        command
            .arg("--host")
            .arg(&self.host)
            .current_dir(&self.root);
        for name in [
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "DOCKER_TLS",
            "DOCKER_TLS_VERIFY",
            "DOCKER_CERT_PATH",
            "COMPOSE_FILE",
            "COMPOSE_PROJECT_NAME",
            "COMPOSE_ENV_FILES",
            "COMPOSE_PROFILES",
            "COMPOSE_REMOVE_ORPHANS",
        ] {
            command.env_remove(name);
        }
        command.env("DOCKER_HOST", &self.host);
        if let Some(config) = env::var_os("WAL_DOCKER_CONFIG").filter(|value| !value.is_empty()) {
            command.env("DOCKER_CONFIG", config);
        }
        if compose {
            command
                .args([
                    "compose",
                    "--project-name",
                    &self.project,
                    "--project-directory",
                ])
                .arg(&self.root)
                .arg("--file")
                .arg(self.root.join("docker-compose.yml"))
                .env("COMPOSE_DISABLE_ENV_FILE", "1")
                .env("WAL_PROJECT", &self.project)
                .env("ROWS", self.rows.to_string());
        }
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let mut child = command
            .args(args)
            .stdin(Stdio::null())
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .process_group(0)
            .spawn()?;
        let deadline = Instant::now() + limit;
        let status = loop {
            let interrupted = INTERRUPTED.load(Ordering::Relaxed);
            let exceeded_output =
                stdout.metadata()?.len() > OUTPUT_LIMIT || stderr.metadata()?.len() > OUTPUT_LIMIT;
            if interrupted || Instant::now() >= deadline || exceeded_output {
                // The unreaped child still reserves this process-group ID.
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                child.wait()?;
                if interrupted {
                    return Err(invalid(
                        "WAL controller interrupted; preserve the current intent and evidence",
                    ));
                }
                if exceeded_output {
                    return Err(invalid("Docker output exceeds 4 MiB"));
                }
                return Err(invalid(format!(
                    "Docker {args:?} exceeded its {} s deadline",
                    limit.as_secs()
                )));
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            thread::sleep(Duration::from_millis(20));
        };
        Ok(Output {
            status,
            stdout: read_output(stdout)?,
            stderr: read_output(stderr)?,
        })
    }

    pub fn get(&self, compose: bool, args: &[&str]) -> Result<String> {
        self.require(args, self.run(compose, args, COMMAND_TIMEOUT)?)
    }

    pub fn require(&self, args: &[&str], output: Output) -> Result<String> {
        if !output.status.success() {
            let status = output
                .status
                .code()
                .or_else(|| output.status.signal().map(|v| -v));
            return Err(invalid(format!(
                "Docker {args:?} failed ({status:?}): {}",
                output.stderr.trim()
            )));
        }
        Ok(output.stdout)
    }

    pub fn daemon(&self) -> Result<String> {
        let info = self.get(false, &["info", "--format", "{{.ID}}"])?;
        let id = info.trim();
        if id.is_empty() || id.chars().any(char::is_whitespace) {
            return Err(invalid("Docker daemon identity missing or invalid"));
        }
        Ok(id.into())
    }

    pub fn service(&self, service: &str) -> Result<Container> {
        let ids = self.get(true, &["ps", "--all", "--quiet", "--no-trunc", service])?;
        self.inspect(ids.trim(), Some(service))
    }

    pub fn inspect(&self, id: &str, service: Option<&str>) -> Result<Container> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("Expected exactly one full Docker container ID"));
        }
        let raw = one(&self.get(false, &["container", "inspect", id])?)?;
        let labels = &raw["Config"]["Labels"];
        let working_dir = labels["com.docker.compose.project.working_dir"]
            .as_str()
            .map(Path::new);
        let actual_service = labels["com.docker.compose.service"].as_str();
        if raw["Id"] != id
            || labels["com.docker.compose.project"] != self.project
            || working_dir != Some(self.root.as_path())
            || service.is_some_and(|v| actual_service != Some(v))
        {
            return Err(invalid(format!(
                "Refusing foreign or replaced container {id}"
            )));
        }
        Ok(Container { id: id.into(), raw })
    }

    pub fn volume(&self, name: &str, role: &str) -> Result<Value> {
        let raw = one(&self.get(false, &["volume", "inspect", name])?)?;
        if raw["Name"] != name
            || raw["Driver"] != "local"
            || raw["Labels"]["com.docker.compose.project"] != self.project
            || raw["Labels"]["com.docker.compose.volume"] != role
            || !raw["Mountpoint"]
                .as_str()
                .is_some_and(|p| Path::new(p).is_absolute())
            || time(text(&raw, "CreatedAt")?).is_err()
        {
            return Err(invalid(format!(
                "Refusing foreign or unidentified volume {name}"
            )));
        }
        Ok(raw)
    }

    pub fn project_containers(&self) -> Result<Vec<String>> {
        let label = format!("label=com.docker.compose.project={}", self.project);
        let ids = self.get(
            false,
            &["ps", "--all", "--quiet", "--no-trunc", "--filter", &label],
        )?;
        Ok(ids.split_whitespace().map(str::to_owned).collect())
    }

    pub fn project_volumes(&self) -> Result<Vec<String>> {
        let label = format!("label=com.docker.compose.project={}", self.project);
        let attributed = self.get(false, &["volume", "ls", "--quiet", "--filter", &label])?;
        let prefix = format!("{}_", self.project);
        let filter = format!("name={prefix}");
        let named = self.get(false, &["volume", "ls", "--quiet", "--filter", &filter])?;
        let mut names: BTreeSet<_> = attributed.split_whitespace().map(str::to_owned).collect();
        names.extend(
            named
                .split_whitespace()
                .filter(|name| {
                    name.strip_prefix(&prefix)
                        .is_some_and(|role| ["data", "wal", "etcd"].contains(&role))
                })
                .map(str::to_owned),
        );
        Ok(names.into_iter().collect())
    }

    pub fn default_network(&self) -> Result<Option<String>> {
        let name = format!("{}_default", self.project);
        let filter = format!("name={name}");
        let names = self.get(
            false,
            &[
                "network",
                "ls",
                "--filter",
                &filter,
                "--format",
                "{{.Name}}",
            ],
        )?;
        Ok(names.lines().any(|line| line == name).then_some(name))
    }

    pub fn verify_network(&self, name: &str) -> Result<()> {
        let raw = one(&self.get(false, &["network", "inspect", name])?)?;
        if raw["Name"] != name
            || raw["Labels"]["com.docker.compose.project"] != self.project
            || raw["Labels"]["com.docker.compose.network"] != "default"
        {
            return Err(invalid(format!(
                "Refusing foreign or unidentified network {name}"
            )));
        }
        Ok(())
    }

    pub fn logs(&self, container: &Container, started: &str, budget: Duration) -> Result<String> {
        let args = [
            "logs",
            "--timestamps",
            "--since",
            started,
            "--tail",
            "2000",
            &container.id,
        ];
        let output = self.run(false, &args, budget)?;
        if !output.status.success() {
            return self.require(&args, output);
        }
        let mut logs = output.stdout;
        logs.push_str(&output.stderr);
        Ok(logs)
    }
}

fn one(body: &str) -> Result<Value> {
    let mut data: Vec<Value> = parse_json(body)?;
    if data.len() != 1 {
        return Err(invalid("Expected one Docker inspect document"));
    }
    Ok(data.swap_remove(0))
}

pub fn text<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(format!("Missing {key}")))
}

pub struct Container {
    pub id: String,
    pub raw: Value,
}

impl Container {
    pub fn started(&self) -> Result<&str> {
        let started = text(&self.raw["State"], "StartedAt")?;
        time(started)?;
        Ok(started)
    }

    pub fn healthy(&self) -> bool {
        self.raw["State"]["Running"] == true && self.raw["State"]["Health"]["Status"] == "healthy"
    }

    pub fn data_volume(&self, docker: &Docker) -> Result<Value> {
        let expected = format!("{}_data", docker.project);
        let mounts = self.raw["Mounts"]
            .as_array()
            .ok_or_else(|| invalid("Missing mount list"))?;
        let data: Vec<&Value> = mounts
            .iter()
            .filter(|v| v["Destination"] == "/data")
            .collect();
        let [mount] = data.as_slice() else {
            return Err(invalid("Expected one /data mount"));
        };
        if mount["Type"] != "volume" || mount["Name"] != expected || mount["RW"] != true {
            return Err(invalid("Expected the owned writable datanode volume"));
        }
        let volume = docker.volume(&expected, "data")?;
        if mount["Source"] != volume["Mountpoint"] {
            return Err(invalid(
                "Mounted datanode volume differs from volume receipt",
            ));
        }
        Ok(volume)
    }
}

pub fn fresh_log_evidence(logs: &str, started: &str, required: &[&str]) -> Result<bool> {
    let started = time(started)?;
    for line in logs.lines() {
        if required.iter().all(|part| line.contains(part))
            && let Some((stamp, _)) = line.split_once(' ')
            && let Ok(stamp) = time(stamp)
            && stamp >= started
        {
            return Ok(true);
        }
    }
    Ok(false)
}
