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
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
const CAP: u64 = 4 * 1024 * 1024;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}
struct ChildGroup(Child);
impl Drop for ChildGroup {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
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
        return Err(invalid("Native Grafana images must be digest-pinned"));
    }
    Ok(())
}

pub struct Docker {
    root: PathBuf,
    pub destination: PathBuf,
    binary: PathBuf,
    endpoint: String,
    project: String,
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
        let project = request["project"]
            .as_str()
            .filter(|s| *s == "obs-incident-platforms")
            .ok_or_else(|| invalid("Unexpected native Grafana project"))?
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
        let mut parent = root.join(if mode == "bootstrap" {
            "results"
        } else {
            ".build"
        });
        directory(&parent)?;
        for part in if mode == "bootstrap" {
            vec!["platforms", "grafana", "bootstrap"]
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
        self.sequence += 1;
        let prefix = format!("command-{:03}", self.sequence);
        let stdout = self.destination.join(format!("{prefix}.stdout"));
        let stderr = self.destination.join(format!("{prefix}.stderr"));
        let mut stdout_file = fresh(&stdout)?;
        let mut stderr_file = fresh(&stderr)?;
        let mut child = ChildGroup(
            Command::new(&self.binary)
                .arg("--config")
                .arg(&self.anonymous)
                .args(["--host", &self.endpoint])
                .args(args)
                .current_dir(&self.root)
                .env_clear()
                .env("LAB_UID", self.uid.to_string())
                .env("COMPOSE_PROJECT_NAME", &self.project)
                .env("PLATFORM", "grafana")
                .env("INGRESS_MODE", "native")
                .env("GRAFANA_BOOTSTRAP_ROOT", &self.root)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let mut output = child.0.stdout.take().unwrap();
        let mut errors = child.0.stderr.take().unwrap();
        nonblocking(&output)?;
        nonblocking(&errors)?;
        let start = Instant::now();
        let result = (|| {
            let (mut out_count, mut err_count) = (0, 0);
            loop {
                if INTERRUPTED.load(Ordering::Relaxed) {
                    return Err(invalid("Native bootstrap interrupted"));
                }
                drain(&mut output, &mut stdout_file, &mut out_count)?;
                drain(&mut errors, &mut stderr_file, &mut err_count)?;
                if let Some(status) = child.0.try_wait()? {
                    // The leader has closed its pipes; collect all buffered bytes.
                    drain(&mut output, &mut stdout_file, &mut out_count)?;
                    drain(&mut errors, &mut stderr_file, &mut err_count)?;
                    return Ok(status);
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
        // Fence/reap a live leader before returning any I/O/deadline failure.
        drop(child);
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
        for (key, role, destination) in [
            ("grafana-prometheus", "prometheus", "/prometheus"),
            ("grafana-loki", "loki", "/data"),
            ("grafana-tempo", "tempo", "/var/tempo"),
            ("grafana-app", "grafana", "/var/lib/grafana"),
            ("grafana-queue", "grafana-collector", "/data/queue"),
        ] {
            let expected = format!("{}_{}", self.project, key);
            if config["volumes"][key]["name"] != expected {
                return Err(invalid("Unexpected Grafana volume configuration"));
            }
            if !names.contains(expected.as_str()) {
                continue;
            }
            let output = self.checked(&["volume", "inspect", &expected])?;
            let rows: Value = serde_json::from_str(&output.stdout).map_err(io::Error::other)?;
            let row = rows
                .as_array()
                .filter(|rows| rows.len() == 1)
                .ok_or_else(|| invalid("Expected one Grafana volume"))?
                .first()
                .unwrap();
            let label = &row["Labels"]["lab.incident-platforms.grafana-checkout"];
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
                    "Unproven Grafana volume ownership: {expected}"
                )));
            }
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
        let project = self.project.clone();
        let file = self.root.join("compose.yaml");
        let root = self.root.clone();
        let mut argv = vec![
            "compose",
            "--project-name",
            &project,
            "--project-directory",
            root.to_str().unwrap(),
            "--env-file",
            "/dev/null",
            "--file",
            file.to_str().unwrap(),
        ];
        argv.extend_from_slice(args);
        self.checked(&argv)
    }
    fn tool(&mut self, args: &[&str], check: bool) -> io::Result<Output> {
        let project = self.project.clone();
        let file = self.root.join("compose.yaml");
        let root = self.root.clone();
        let mut argv = vec![
            "compose",
            "--project-name",
            &project,
            "--project-directory",
            root.to_str().unwrap(),
            "--env-file",
            "/dev/null",
            "--file",
            file.to_str().unwrap(),
            "run",
            "--rm",
            "--no-deps",
            "incident-workload",
        ];
        argv.extend_from_slice(args);
        if check {
            self.checked(&argv)
        } else {
            self.capture(&argv)
        }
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
        pinned(
            row["Config"]["Image"]
                .as_str()
                .ok_or_else(|| invalid("Missing role image"))?,
        )?;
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
