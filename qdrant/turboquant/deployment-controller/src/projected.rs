//! Test-only Docker transport. It runs a filtered unit-test helper, not Docker.
use crate::{
    NativeResult, records,
    transport::{Lab, PROJECT},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, fs::symlink},
    path::{Path, PathBuf},
};

pub(crate) struct Fixture {
    _temporary: tempfile::TempDir,
    pub root: PathBuf,
    pub lab: Lab,
    control: PathBuf,
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}
impl Fixture {
    pub fn new() -> NativeResult<Self> {
        let temporary = tempfile::tempdir()?;
        let repository = temporary.path().canonicalize()?.join("repo");
        let root = repository.join("qdrant/turboquant");
        let original = Path::new(env!("CARGO_MANIFEST_DIR"));
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/records.rs",
            "src/transport.rs",
            "src/workflow.rs",
            "src/actors.rs",
            "src/oracles.rs",
            "src/storage.rs",
            "src/projected.rs",
        ] {
            let target = root.join("deployment-controller").join(name);
            fs::create_dir_all(target.parent().unwrap())?;
            fs::copy(original.join(name), target)?;
        }
        for module in ["process", "state"] {
            let target = repository.join(format!(
                "greptimedb/docker-compose-cluster/deployment-controller/src/{module}.rs"
            ));
            fs::create_dir_all(target.parent().unwrap())?;
            let link = original.join(format!("source-links/{module}.rs"));
            fs::copy(link.canonicalize()?, target)?;
            let target = root.join(format!("deployment-controller/source-links/{module}.rs"));
            fs::create_dir_all(target.parent().unwrap())?;
            symlink(fs::read_link(link)?, target)?;
        }
        fs::copy(
            original.parent().unwrap().join("docker-compose.yml"),
            root.join("docker-compose.yml"),
        )?;
        fs::create_dir(root.join("results"))?;
        assert_eq!(records::source(&root)?, env!("QDRANT_CONTROLLER_SOURCE"));
        let control = repository.join("fake-docker");
        fs::create_dir(&control)?;
        let docker = control.join("docker");
        let executable = std::env::current_exe()?;
        let script = format!(
            "#!/bin/sh\nset -eu\nprintf '%s\\0' \"$@\" > {args}\n/bin/rm -f {reply} {status}\nQDRANT_PROJECTED_DOCKER={directory} {executable} --ignored --exact projected::tests::fake_docker --nocapture > {diagnostic} 2>&1\n/bin/cat {reply}\nread status < {status}\nexit \"$status\"\n",
            args = quote(&control.join("args")),
            reply = quote(&control.join("reply")),
            status = quote(&control.join("status")),
            directory = quote(&control),
            executable = quote(&executable),
            diagnostic = quote(&control.join("helper.log"))
        );
        fs::write(&docker, script)?;
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o700))?;
        fs::write(
            control.join("state.json"),
            serde_json::to_vec(
                &json!({"containers":[],"volume_names":[],"volumes":{},"calls":[]}),
            )?,
        )?;
        let lab = Lab::projected(root.clone(), docker)?;
        Ok(Self {
            _temporary: temporary,
            root,
            lab,
            control,
        })
    }
    pub fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.control.join("state.json")).unwrap()).unwrap()
    }
    pub fn diagnostic(&self) -> String {
        fs::read_to_string(self.control.join("helper.log")).unwrap_or_default()
    }
    pub fn set(&self, state: &Value) {
        fs::write(
            self.control.join("state.json"),
            serde_json::to_vec(state).unwrap(),
        )
        .unwrap();
    }
    pub fn container(&self, service: &str, id: &str) -> Value {
        json!({"Id":id,"Image":format!("sha256:{}","c".repeat(64)),"Config":{"Env":["SYNTHETIC_SECRET_DO_NOT_CAPTURE"],"Labels":{"com.docker.compose.project":PROJECT,"com.docker.compose.project.working_dir":self.root,"com.docker.compose.service":service,"lab.qdrant.invocation":"","lab.qdrant.replacement":"","sensitive-test-label":"SYNTHETIC_SECRET_DO_NOT_CAPTURE"}},"State":{"StartedAt":"2026-12-05T00:00:00Z","Running":false,"ExitCode":137,"Health":{"Log":["SYNTHETIC_SECRET_DO_NOT_CAPTURE"]}},"Mounts":[]})
    }
    pub fn install_phase_sources(&self) -> NativeResult<PathBuf> {
        let origin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("scripts/observation-report")
            .canonicalize()?;
        let target = self
            .root
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("greptimedb/docker-compose-cluster/scripts/observation-report");
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/acknowledgements.rs",
            "src/disruption.rs",
            "src/operator.rs",
            "src/region.rs",
            "src/tests.rs",
        ] {
            let path = target.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::copy(origin.join(name), path)?;
        }
        fs::create_dir(self.root.join("scripts"))?;
        symlink(
            "../../../greptimedb/docker-compose-cluster/scripts/observation-report",
            self.root.join("scripts/observation-report"),
        )?;
        let binary = self
            .root
            .join(".build/observation-report/debug/greptime-observation-report");
        fs::create_dir_all(binary.parent().unwrap())?;
        fs::write(binary, b"projected placeholder; never executed")?;
        Ok(target)
    }
    pub fn install_policy(&self) -> NativeResult<()> {
        let original = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/policy.rs",
        ] {
            let target = self.root.join("shard-recovery").join(name);
            fs::create_dir_all(target.parent().unwrap())?;
            fs::copy(original.join("shard-recovery").join(name), target)?;
        }
        let target = self
            .root
            .join(".build/shard-recovery/debug/qdrant-shard-recovery");
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(
            original.join(".build/shard-recovery/debug/qdrant-shard-recovery"),
            target,
        )?;
        Ok(())
    }
    pub fn install_phase_binary(&self) -> NativeResult<()> {
        self.install_phase_sources()?;
        let original = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        fs::copy(
            original.join(".build/observation-report/debug/greptime-observation-report"),
            self.root
                .join(".build/observation-report/debug/greptime-observation-report"),
        )?;
        Ok(())
    }
    pub fn install_make(&self) -> NativeResult<()> {
        let original = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        fs::copy(original.join("Makefile"), self.root.join("Makefile"))?;
        let tools = self.root.parent().unwrap().parent().unwrap().join("tools");
        fs::create_dir_all(&tools)?;
        fs::copy(
            original
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("tools/compose-archive.mk"),
            tools.join("compose-archive.mk"),
        )?;
        // Satisfy the archive's read-only source-link guard so this control
        // reaches native admission, rather than passing on a missing fixture.
        let source = self
            .root
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("greptimedb/single-node/context-preparer");
        fs::create_dir_all(source)?;
        symlink(
            "../../greptimedb/single-node/context-preparer",
            self.root.join("lifecycle-archive"),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell launcher passes argv through a NUL-delimited fixture file, then
    /// runs only this Rust test. Libtest output never becomes protocol output.
    #[test]
    #[ignore = "invoked only by the projected Docker launcher"]
    fn fake_docker() {
        let Some(directory) = std::env::var_os("QDRANT_PROJECTED_DOCKER") else {
            return;
        };
        let directory = PathBuf::from(directory);
        let bytes = fs::read(directory.join("args")).unwrap();
        let all: Vec<_> = bytes
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8(arg.to_vec()).unwrap())
            .collect();
        assert_eq!(all[0], "--host");
        assert!(all[1].starts_with("unix:///"));
        assert_eq!(all[2], "--config");
        let args = &all[4..];
        let mut state: Value =
            serde_json::from_slice(&fs::read(directory.join("state.json")).unwrap()).unwrap();
        state["calls"].as_array_mut().unwrap().push(json!(args));
        let mut status = 0;
        let reply = match args[0].as_str() {
            "info" => "projected-daemon\n".to_owned(),
            "ps" => {
                let service = args
                    .iter()
                    .find_map(|arg| arg.strip_prefix("label=com.docker.compose.service="));
                state["containers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| {
                        service.is_none_or(|s| {
                            row["Config"]["Labels"]["com.docker.compose.service"] == s
                        })
                    })
                    .map(|row| format!("{}\n", row["Id"].as_str().unwrap()))
                    .collect()
            }
            "volume" if args[1] == "ls" => state["volume_names"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| format!("{}\n", name.as_str().unwrap()))
                .collect(),
            "inspect" => {
                assert_eq!(args[1], "--format");
                assert!(!args[2].contains("Env") && !args[2].contains("Health"));
                let id = args.last().unwrap();
                let raw = state["containers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["Id"] == id.as_str())
                    .unwrap();
                let mut projected = raw.clone();
                projected["Config"].as_object_mut().unwrap().remove("Env");
                projected["Config"]["Labels"]
                    .as_object_mut()
                    .unwrap()
                    .remove("sensitive-test-label");
                projected["State"].as_object_mut().unwrap().remove("Health");
                serde_json::to_string(&projected).unwrap()
            }
            "volume" if args[1] == "inspect" => {
                assert_eq!(args[2], "--format");
                let row = &state["volumes"][args.last().unwrap()];
                if row.is_null() {
                    status = 1;
                    "no volume".into()
                } else {
                    serde_json::to_string(row).unwrap()
                }
            }
            "exec" if args.len() == 8 && args[2] == "/probe" && args[3] == "api" => {
                let key = format!("{}:{}:{}", args[4], args[5], args[6]);
                if let Some(value) = state["api"].get(&key) {
                    serde_json::to_string(&json!({"status":"ok","result":value})).unwrap()
                } else {
                    status = 1;
                    format!("unconfigured projected API {key}")
                }
            }
            _ => {
                status = 1;
                "projected mutation refused".into()
            }
        };
        fs::write(
            directory.join("state.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        fs::write(directory.join("reply"), reply).unwrap();
        fs::write(directory.join("status"), format!("{status}\n")).unwrap();
    }

    #[test]
    fn foreign_same_name_project_is_refused_without_capturing_its_credentials() {
        let fixture = Fixture::new().unwrap();
        let id = "a".repeat(64);
        let mut row = fixture.container("q2", &id);
        row["Config"]["Labels"]["com.docker.compose.project.working_dir"] =
            json!("/foreign-checkout");
        let mut state = fixture.state();
        state["containers"] = json!([row]);
        fixture.set(&state);
        let error = fixture
            .lab
            .inspect_id(&id, Some("q2"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Foreign or replaced"),
            "{error}; {}",
            fixture.diagnostic()
        );
        assert_eq!(fixture.state()["calls"].as_array().unwrap().len(), 1);
        for entry in fs::read_dir(fixture.root.join("results/process-evidence")).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("SYNTHETIC_SECRET_DO_NOT_CAPTURE"));
        }
    }
    #[test]
    fn legacy_mutations_and_archive_refuse_an_unfinished_native_session() {
        let fixture = Fixture::new().unwrap();
        fixture.install_make().unwrap();
        for marker in ["controller-active.json", "pending-replacement.json"] {
            let path = fixture.root.join("results").join(marker);
            let retained = json!({"case":"retained-native-or-legacy-case"});
            records::save(&path, &retained).unwrap();
            for target in [
                "docker-up",
                "up",
                "test",
                "down",
                "docker-down",
                "archive-completed-lifecycle",
            ] {
                let output = std::process::Command::new("/usr/bin/make")
                    .arg(target)
                    .current_dir(&fixture.root)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .output()
                    .unwrap();
                assert!(!output.status.success(), "{target}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("Native controller has unresolved state"),
                    "{target}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    !String::from_utf8_lossy(&output.stdout).contains("docker compose"),
                    "{target}"
                );
            }
            records::remove(&path, &retained).unwrap();
        }
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
}
