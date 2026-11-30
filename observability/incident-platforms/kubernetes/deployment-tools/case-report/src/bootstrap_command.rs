//! Bounded, private commands and attempt publication for the two native bootstraps.
use crate::invalid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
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
pub(crate) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

pub(crate) trait Transport {
    fn kube(&mut self, args: &[String], timeout: Duration) -> io::Result<Value>;
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()>;
    fn elapsed(&self) -> Duration;
    fn pause(&mut self);
}
#[derive(Clone, Copy)]
pub(crate) enum Platform {
    ClickStack,
    Signoz,
}
impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::ClickStack => "clickstack",
            Self::Signoz => "signoz",
        }
    }
    fn parent(self) -> &'static str {
        match self {
            Self::ClickStack => "bootstrap",
            Self::Signoz => "bootstrap-attempts",
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Output {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}
impl Output {
    pub fn log(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}
struct ActiveChild(Child);
impl Drop for ActiveChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
}
fn regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    for part in path.ancestors() {
        if fs::symlink_metadata(part)?.file_type().is_symlink() {
            return Err(invalid("Linked bootstrap path"));
        }
    }
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("Expected regular bootstrap file"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("Oversized bootstrap file"));
    }
    Ok(bytes)
}
fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}
struct PrivateConfig(PathBuf);
impl Drop for PrivateConfig {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) struct Session {
    binary: PathBuf,
    helm: Option<PathBuf>,
    root: PathBuf,
    destination: PathBuf,
    private: PrivateConfig,
    config_sha: Vec<u8>,
    lab_sha: Vec<u8>,
    configuration: Value,
    platform: Platform,
    started: Instant,
    sequence: usize,
}
impl Session {
    pub fn open(root: &Path, request: &Value, platform: Platform) -> io::Result<Self> {
        let system = platform.name();
        if root.file_name().and_then(|s| s.to_str()) != Some(system) || root.canonicalize()? != root
        {
            return Err(invalid("Expected owned bootstrap working directory"));
        }
        let lab_bytes = regular(&root.join("deploy/lab.json"), CAP)?;
        let configuration: Value = serde_json::from_slice(&lab_bytes).map_err(io::Error::other)?;
        if configuration["system"] != system
            || configuration["cluster"] != format!("{system}-incident")
            || configuration["namespace"] != "incident-lab"
        {
            return Err(invalid("Unexpected bootstrap deployment identity"));
        }
        let attempt = request["attempt"]
            .as_str()
            .filter(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
            .ok_or_else(|| invalid("Invalid bootstrap attempt ID"))?;
        let binary = PathBuf::from(
            request["kubectl"]
                .as_str()
                .ok_or_else(|| invalid("Missing kubectl executable"))?,
        );
        if !binary.is_absolute() || !fs::metadata(&binary)?.is_file() {
            return Err(invalid("Expected installed kubectl executable"));
        }
        let config = regular(&root.join("results/kubeconfig"), CAP)?;
        let config_digest = Sha256::digest(&config);
        if request["kubeconfig_sha256"] != format!("{config_digest:x}") {
            return Err(invalid(
                "Private kubeconfig differs from ownership validation",
            ));
        }
        let parent = root.join("results").join(platform.parent());
        match fs::symlink_metadata(&parent) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(invalid("Linked bootstrap evidence directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&parent)?,
            Err(e) => return Err(e),
        }
        if parent.canonicalize()? != parent {
            return Err(invalid("Linked bootstrap evidence directory"));
        }
        let destination = parent.join(attempt);
        fs::create_dir(&destination)?;
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o700))?;
        unsafe {
            libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, interrupt as *const () as libc::sighandler_t);
        }
        let path = destination.join("kubeconfig");
        let mut sealed = create(&path)?;
        let private = PrivateConfig(path);
        sealed.write_all(&config)?;
        sealed.sync_all()?;
        drop(sealed);
        fs::create_dir(destination.join("cache"))?;
        let mut session = Self {
            binary,
            helm: request["helm"].as_str().map(PathBuf::from),
            root: root.into(),
            destination,
            private,
            config_sha: config_digest.to_vec(),
            lab_sha: Sha256::digest(&lab_bytes).to_vec(),
            configuration,
            platform,
            started: Instant::now(),
            sequence: 0,
        };
        session.save("tooling.json",&json!({"compiled_source_sha256":env!("REPORT_SOURCE_SHA256"),"kubeconfig_sha256":format!("{config_digest:x}"),"host_adapter_sha256":format!("{:x}",Sha256::digest(regular(&root.join("scripts/bootstrap.py"),CAP)?)),"host_launch_sha256":format!("{:x}",Sha256::digest(regular(&root.parent().unwrap().join("deployment-tools/evidence_check.py"),CAP)?))}))?;
        Ok(session)
    }
    fn guard(&self) -> io::Result<()> {
        if interrupted() {
            return Err(invalid("Bootstrap interrupted"));
        }
        if Sha256::digest(regular(&self.root.join("results/kubeconfig"), CAP)?).as_slice()
            != self.config_sha
        {
            return Err(invalid("Private kubeconfig changed during bootstrap"));
        }
        if Sha256::digest(regular(&self.private.0, CAP)?).as_slice() != self.config_sha {
            return Err(invalid("Sealed kubeconfig changed during bootstrap"));
        }
        if Sha256::digest(regular(&self.root.join("deploy/lab.json"), CAP)?).as_slice()
            != self.lab_sha
        {
            return Err(invalid("Deployment configuration changed during bootstrap"));
        }
        Ok(())
    }
    fn capture(&mut self, args: &[String], allowance: Duration, helm: bool) -> io::Result<Output> {
        self.guard()?;
        let timeout = if matches!(self.platform, Platform::Signoz) {
            allowance.min(Duration::from_secs(640).saturating_sub(self.started.elapsed()))
        } else {
            allowance
        };
        if timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Native bootstrap total deadline exceeded",
            ));
        }
        let binary = if helm {
            self.helm
                .as_ref()
                .ok_or_else(|| invalid("helm is required for zero-replica startup"))?
        } else {
            &self.binary
        };
        if !binary.is_absolute() || !fs::metadata(binary)?.is_file() {
            return Err(invalid("Expected installed bootstrap executable"));
        }
        self.sequence += 1;
        let prefix = format!("command-{:03}", self.sequence);
        let stdout = self.destination.join(format!("{prefix}.stdout"));
        let stderr = self.destination.join(format!("{prefix}.stderr"));
        let mut command = Command::new(binary);
        command.env_clear();
        command
            .arg("--kubeconfig")
            .arg(&self.private.0)
            .arg(if helm { "--kube-context" } else { "--context" })
            .arg(format!("kind-{}-incident", self.platform.name()))
            .args(["--namespace", "incident-lab"]);
        if !helm {
            command
                .arg("--cache-dir")
                .arg(self.destination.join("cache"));
        }
        for (key, path) in [
            ("HELM_CACHE_HOME", "helm-cache"),
            ("HELM_CONFIG_HOME", "helm-config"),
            ("HELM_DATA_HOME", "helm-data"),
            ("HELM_REGISTRY_CONFIG", "helm-registry.json"),
            ("HELM_REPOSITORY_CONFIG", "helm-repositories.yaml"),
            ("HELM_REPOSITORY_CACHE", "helm-repository-cache"),
            ("HELM_PLUGINS", "helm-plugins"),
        ] {
            command.env(key, self.destination.join(path));
        }
        let mut child = ActiveChild(
            command
                .args(args)
                .current_dir(&self.root)
                .env_remove("HOME")
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(create(&stdout)?)
                .stderr(create(&stderr)?)
                .spawn()?,
        );
        let start = Instant::now();
        let status = loop {
            if interrupted() {
                return Err(invalid("Bootstrap interrupted"));
            }
            if fs::metadata(&stdout)?.len() > CAP || fs::metadata(&stderr)?.len() > CAP {
                return Err(invalid("Oversized bootstrap command output"));
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Bootstrap command deadline exceeded",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        };
        File::open(&stdout)?.sync_all()?;
        File::open(&stderr)?.sync_all()?;
        self.guard()?;
        Ok(Output {
            exit: status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1)),
            stdout: String::from_utf8(regular(&stdout, CAP)?).map_err(io::Error::other)?,
            stderr: String::from_utf8(regular(&stderr, CAP)?).map_err(io::Error::other)?,
        })
    }
    pub fn raw_kube(&mut self, args: &[String], timeout: Duration) -> io::Result<Output> {
        self.capture(args, timeout, false)
    }
    pub fn upgrade_signoz(&mut self) -> io::Result<Output> {
        self.guard()?;
        let release = &self.configuration["releases"][0];
        if !matches!(self.platform, Platform::Signoz)
            || release["name"] != "signoz"
            || release["values"] != "deploy/values.yaml"
        {
            return Err(invalid("Unexpected pinned SigNoz release"));
        }
        let chart = regular(
            &self.root.join(".build/charts/signoz.tgz"),
            32 * 1024 * 1024,
        )?;
        let chart_sha = format!("{:x}", Sha256::digest(&chart));
        if release["sha256"] != chart_sha {
            return Err(invalid(
                "Pinned chart checksum differs; run normal make up to prepare it",
            ));
        }
        let values = regular(&self.root.join("deploy/values.yaml"), CAP)?;
        let archive = self.destination.join("signoz.tgz");
        let settings = self.destination.join("values.yaml");
        for (path, bytes) in [(&archive, &chart), (&settings, &values)] {
            let mut file = create(path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        self.save("helm-inputs.json",&json!({"chart_sha256":chart_sha,"values_sha256":format!("{:x}",Sha256::digest(&values))}))?;
        self.capture(
            &[
                "upgrade".into(),
                "signoz".into(),
                archive.to_string_lossy().into_owned(),
                "--values".into(),
                settings.to_string_lossy().into_owned(),
                "--wait".into(),
                "--timeout".into(),
                "5m".into(),
            ],
            Duration::from_secs(310),
            true,
        )
    }
    pub fn save_text(&mut self, name: &str, text: &str) -> io::Result<()> {
        let path = self.destination.join(name);
        let next = path.with_extension("next");
        let mut file = create(&next)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(next, path)?;
        File::open(&self.destination)?.sync_all()
    }
    pub fn finish(mut self, outcome: io::Result<()>, scope: &str) -> io::Result<Value> {
        let cleanup = fs::remove_file(&self.private.0)
            .and_then(|()| File::open(&self.destination)?.sync_all());
        let outcome = match (outcome, cleanup) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(e), Ok(())) => Err(e),
            (Ok(()), Err(e)) => Err(invalid(format!("Private kubeconfig cleanup failed: {e}"))),
            (Err(e), Err(c)) => Err(invalid(format!(
                "{e}; private kubeconfig cleanup failed: {c}"
            ))),
        };
        if let Err(error) = outcome {
            let failure =
                json!({"native_bootstrap_passed":false,"error":error.to_string(),"scope":scope});
            if let Err(saved) = self.save("failure.json", &failure) {
                return Err(invalid(format!("{error}; failure receipt: {saved}")));
            }
            return Err(error);
        }
        self.save(
            "status.json",
            &json!({"native_bootstrap_passed":true,"scope":scope}),
        )?;
        Ok(
            json!({"attempt":self.destination.file_name().unwrap().to_str(),"native_bootstrap_passed":true}),
        )
    }
}
impl Transport for Session {
    fn kube(&mut self, args: &[String], timeout: Duration) -> io::Result<Value> {
        let output = self.raw_kube(args, timeout)?;
        if output.exit != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Bootstrap kubectl failed; inspect retained command stderr",
            ));
        }
        if args.first().is_some_and(|a| a == "rollout") {
            return Ok(Value::Null);
        }
        serde_json::from_str(&output.stdout).map_err(|e| invalid(e.to_string()))
    }
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
        let mut text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
        text.push('\n');
        self.save_text(name, &text)
    }
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    fn pause(&mut self) {
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session(script: &str) -> (tempfile::TempDir, Session) {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().canonicalize().unwrap();
        let root = base.join("clickstack");
        for directory in [
            root.join("deploy"),
            root.join("results"),
            root.join("scripts"),
            base.join("deployment-tools"),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(root.join("deploy/lab.json"),br#"{"system":"clickstack","cluster":"clickstack-incident","namespace":"incident-lab"}"#).unwrap();
        fs::write(root.join("results/kubeconfig"), b"private").unwrap();
        fs::write(root.join("scripts/bootstrap.py"), b"adapter").unwrap();
        fs::write(base.join("deployment-tools/evidence_check.py"), b"launch").unwrap();
        let binary = base.join("fake-kubectl");
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let request = json!({"attempt":"a".repeat(32),"kubectl":binary,"kubeconfig_sha256":format!("{:x}",Sha256::digest(b"private"))});
        let session = Session::open(&root, &request, Platform::ClickStack).unwrap();
        (temporary, session)
    }
    #[test]
    fn stalled_command_fences_descendants_and_retains_logs() {
        let (_temporary, mut session) = session(
            "#!/bin/sh\n/bin/sh -c 'sleep 1; echo alive > \"$1\"' child orphan-marker &\nwait\n",
        );
        let started = Instant::now();
        let error = session
            .raw_kube(&["get".into(), "pods".into()], Duration::from_millis(75))
            .unwrap_err();
        assert!(error.to_string().contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(session.destination.join("command-001.stdout").is_file());
        assert!(session.destination.join("command-001.stderr").is_file());
        thread::sleep(Duration::from_millis(1100));
        assert!(!session.root.join("orphan-marker").exists());
        assert!(
            Command::new(&session.binary)
                .current_dir(&session.root)
                .status()
                .unwrap()
                .success()
        );
        assert!(session.root.join("orphan-marker").exists());
    }
    #[test]
    fn signoz_total_deadline_refuses_before_spawning() {
        let (_temporary, mut session) = session("#!/bin/sh\nexit 0\n");
        session.platform = Platform::Signoz;
        session.started = Instant::now()
            .checked_sub(Duration::from_secs(641))
            .unwrap();
        assert_eq!(
            session
                .raw_kube(&["get".into(), "pods".into()], Duration::from_secs(310))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(session.sequence, 0);
    }

    #[test]
    fn replaced_private_config_refuses_before_any_subprocess() {
        let (_temporary, mut session) = session("#!/bin/sh\nexit 0\n");
        fs::write(session.root.join("results/kubeconfig"), b"replacement").unwrap();
        assert!(
            session
                .raw_kube(&["get".into(), "pods".into()], Duration::from_secs(1))
                .unwrap_err()
                .to_string()
                .contains("kubeconfig changed")
        );
        assert_eq!(session.sequence, 0);
    }
}
