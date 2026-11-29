use crate::process::{Runner, success};
use crate::{Result, state};
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf, process::Command};
pub const IMAGE: &str =
    "apache/ozone:2.2.2@sha256:7e1a0aeb319c834078f65a45ace78e78d2b39a298705a8659f65a83c6dc16998";
pub const ROLES: [&str; 12] = [
    "init-storage",
    "scm1",
    "scm2",
    "scm3",
    "om1",
    "om2",
    "om3",
    "dn1",
    "dn2",
    "dn3",
    "dn4",
    "gateway",
];
// Fixed installation paths only: never inherit the user's Docker config,
// credential helpers or per-user plugin search directories.
fn anonymous_config() -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(
        &serde_json::json!({"cliPluginsExtraDirs":[
            "/Applications/Docker.app/Contents/Resources/cli-plugins",
            "/usr/local/lib/docker/cli-plugins",
            "/usr/local/libexec/docker/cli-plugins",
            "/usr/lib/docker/cli-plugins",
            "/usr/libexec/docker/cli-plugins"
        ]}),
    )?)
}
#[derive(Clone)]
pub struct Lab {
    pub root: PathBuf,
    pub results: PathBuf,
    pub project: String,
    pub runner: Runner,
    pub(crate) endpoint: String,
    pub(crate) uid: String,
    pub(crate) docker_program: PathBuf,
    pub(crate) task_lock: std::sync::Arc<std::sync::Mutex<()>>,
}
impl Lab {
    pub fn new(root: PathBuf) -> Result<Self> {
        let runner = Runner::new(root.clone())?;
        let endpoint = success(
            runner.run(
                Command::new("docker").args([
                    "context",
                    "inspect",
                    "--format",
                    "{{(index .Endpoints \"docker\").Host}}",
                ]),
                15,
            )?,
            "local Docker endpoint",
        )?;
        if !endpoint.starts_with("unix:///") {
            return Err("Only a local Unix Docker endpoint is allowed".into());
        }
        let uid = std::env::var("LAB_UID").map_err(|_| "Use Make: LAB_UID is required")?;
        uid.parse::<u32>()?;
        let anonymous = root.join(".build/anonymous-docker");
        state::real_tree(&anonymous, true)?;
        std::fs::create_dir_all(&anonymous)?;
        state::replace_file(&anonymous.join("config.json"), &anonymous_config()?)?;
        Ok(Self {
            results: root.join("results"),
            project: crate::process::namespace(&root),
            root,
            runner,
            endpoint,
            uid,
            docker_program: "docker".into(),
            task_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
        })
    }
    pub fn docker(&self, args: &[&str], limit: u64) -> Result<std::process::Output> {
        self.runner.run(&mut self.docker_command(args)?, limit)
    }
    pub(crate) fn recovery_docker(
        &self,
        args: &[&str],
        limit: u64,
    ) -> Result<std::process::Output> {
        self.runner
            .run_recovery(&mut self.docker_command(args)?, limit)
    }
    fn docker_command(&self, args: &[&str]) -> Result<Command> {
        let mut c = Command::new(&self.docker_program);
        c.args(args);
        for (k, _) in std::env::vars_os() {
            let key = k.to_string_lossy();
            if key.starts_with("AWS_")
                || key.starts_with("DOCKER_")
                || key.starts_with("COMPOSE_")
                || key.starts_with("OZONE_LAB_")
                || matches!(
                    key.as_ref(),
                    "DOCKER_CONTEXT" | "DOCKER_HOST" | "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY"
                )
            {
                c.env_remove(k);
            }
        }
        let owner_path = self.results.join("native-ownership.json");
        let image = if args.first() == Some(&"compose") && owner_path.exists() {
            let owner: Value = state::read_json(&owner_path)?;
            owner["workload_image"]
                .as_str()
                .ok_or("Sealed workload image")?
                .to_owned()
        } else {
            format!("{}-workload:local", self.project)
        };
        c.env("DOCKER_HOST", &self.endpoint)
            .env("DOCKER_CONFIG", self.root.join(".build/anonymous-docker"))
            .env("LAB_UID", &self.uid)
            .env("OZONE_LAB_WORKLOAD_IMAGE", image)
            .env("OZONE_LAB_JOURNAL", self.results.join("native-state"))
            .env("AWS_CONFIG_FILE", "/dev/null")
            .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
            .env("AWS_EC2_METADATA_DISABLED", "true");
        Ok(c)
    }
    pub(crate) fn compose_preflight(&self) -> Result<()> {
        self.compose(&["version"], 30).map_err(|error| {
            format!("Docker Compose prerequisite unavailable with the lab's anonymous Docker config; no resources created: {error}")
        })?;
        self.compose(&["config", "--quiet"], 30).map_err(|error| {
            format!("Invalid lab Compose configuration; no resources created: {error}")
        })?;
        Ok(())
    }
    pub fn compose(&self, args: &[&str], limit: u64) -> Result<String> {
        let path = self.root.join("compose.yaml");
        let mut full = vec![
            "compose",
            "--env-file",
            "/dev/null",
            "--project-name",
            &self.project,
            "--project-directory",
            self.root.to_str().ok_or("UTF8 root")?,
            "--file",
            path.to_str().ok_or("UTF8 compose")?,
        ];
        full.extend(args);
        success(self.docker(&full, limit)?, "Compose")
    }
    pub fn inspect(&self, kind: &str, id: &str) -> Result<Value> {
        let values: Vec<Value> = serde_json::from_str(&success(
            self.docker(&[kind, "inspect", id], 30)?,
            "inspect native identity",
        )?)?;
        if values.len() != 1 {
            return Err("Expected exactly one native identity".into());
        }
        Ok(values[0].clone())
    }
    pub fn names(&self, kind: &str, label: bool) -> Result<Vec<Value>> {
        let filter = format!("label=com.docker.compose.project={}", self.project);
        let mut a = vec![kind, "ls", "--format", "{{json .}}"];
        if kind == "container" {
            a.extend(["--all", "--no-trunc"]);
        } else if kind == "network" {
            a.push("--no-trunc");
        }
        if label {
            a.extend(["--filter", &filter]);
        }
        let text = success(self.docker(&a, 30)?, "enumerate resources")?;
        let mut found = BTreeSet::new();
        let mut rows = Vec::new();
        for line in text.lines() {
            let v: Value = serde_json::from_str(line)?;
            let key = if kind == "volume" {
                v["Name"].as_str()
            } else {
                v["ID"].as_str()
            }
            .ok_or("Malformed native resource enumeration")?;
            if key.is_empty()
                || !found.insert(key.to_owned())
                || kind != "volume"
                    && (key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err("Malformed/duplicate resource identity".into());
            }
            rows.push(v)
        }
        Ok(rows)
    }
    pub fn absent(&self, kind: &str, name: &str) -> Result<bool> {
        let all = self.names(kind, false)?;
        let count = all
            .iter()
            .filter(|x| x["Name"] == name || x["Names"] == name || x["ID"] == name)
            .count();
        if count > 1 {
            return Err(
                format!("Ambiguous expected {kind} name {name}; preserve all resources").into(),
            );
        }
        Ok(count == 0)
    }
    pub fn api(&self, path: &str) -> Result<Value> {
        if !path.starts_with('/') || path.contains("..") || path.contains('#') {
            return Err("Unsafe Docker API path".into());
        }
        let url = format!("http://localhost{path}");
        let mut c = Command::new("curl");
        c.args([
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "10",
            "--noproxy",
            "*",
            "--unix-socket",
            self.endpoint
                .strip_prefix("unix://")
                .ok_or("local socket")?,
            &url,
        ]);
        Ok(serde_json::from_str(&success(
            self.runner.run(&mut c, 15)?,
            "local Docker API",
        )?)?)
    }
}

#[cfg(test)]
impl Lab {
    pub(crate) fn fixture(root: PathBuf, script: &str) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(root.join("results"))?;
        let docker = root.join("fake-docker");
        std::fs::write(&docker, script)?;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            results: root.join("results"),
            project: "fixture".into(),
            runner: Runner::new(root.clone())?,
            root,
            endpoint: "unix:///fixture".into(),
            uid: "1000".into(),
            docker_program: docker,
            task_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anonymous_config_has_only_installed_plugin_paths_and_no_credentials() -> Result<()> {
        let config: Value = serde_json::from_slice(&anonymous_config()?)?;
        assert_eq!(config.as_object().unwrap().len(), 1);
        let dirs = config["cliPluginsExtraDirs"].as_array().unwrap();
        assert!(dirs.contains(&Value::from(
            "/Applications/Docker.app/Contents/Resources/cli-plugins"
        )));
        assert!(dirs.contains(&Value::from("/usr/libexec/docker/cli-plugins")));
        assert!(dirs.iter().all(|v| v.as_str().unwrap().starts_with('/')));
        Ok(())
    }
    #[test]
    fn missing_compose_stops_bootstrap_before_intent_or_resource_calls() -> Result<()> {
        let root = state::test_directory("compose-prerequisite")?;
        let lab = Lab::fixture(
            root.clone(),
            "#!/bin/sh\nprintf '%s\n' \"$*\" >> calls\ncase \"$*\" in *'version') echo 'compose unavailable' >&2; exit 1;; *) touch unexpected-resource-call; exit 2;; esac\n",
        )?;
        let error = lab.bootstrap().unwrap_err().to_string();
        assert!(
            error.contains("Docker Compose prerequisite unavailable"),
            "{error}"
        );
        assert!(!root.join("results/bootstrap-intent.json").exists());
        assert!(!root.join("unexpected-resource-call").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("calls"))?.lines().count(),
            1
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn invalid_compose_blocks_before_intent_or_native_inventory() -> Result<()> {
        let root = state::test_directory("compose-config")?;
        let lab = Lab::fixture(
            root.clone(),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> calls\ncase \"$*\" in *'version') exit 0;; *'config --quiet') echo 'invalid yaml' >&2; exit 1;; *) touch unexpected-resource-call; exit 2;; esac\n",
        )?;
        assert!(
            lab.bootstrap()
                .unwrap_err()
                .to_string()
                .contains("Invalid lab Compose configuration")
        );
        assert!(!root.join("results/bootstrap-intent.json").exists());
        assert!(!root.join("unexpected-resource-call").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("calls"))?.lines().count(),
            2
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn duplicate_expected_network_name_is_not_adopted() -> Result<()> {
        let root = state::test_directory("network-name")?;
        let script = format!(
            "#!/bin/sh\necho '{{\"ID\":\"{}\",\"Name\":\"fixture_lab\"}}'\necho '{{\"ID\":\"{}\",\"Name\":\"fixture_lab\"}}'\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        let lab = Lab::fixture(root.clone(), &script)?;
        assert!(lab.absent("network", "fixture_lab").is_err());
        assert!(lab.absent("network", "unrelated")?);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
