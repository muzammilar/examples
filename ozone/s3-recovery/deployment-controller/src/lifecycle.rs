use crate::deployment::{IMAGE, Lab, ROLES};
use crate::ownership::capture_inventory;
use crate::process::success;
use crate::source::{controller_source, inputs, workload_manifest};
use crate::{Result, state};
use crate::{history, scenarios, topology};
use serde_json::{Value, json};
use std::{fs, time::Duration};
impl Lab {
    pub fn run(&self, action: &str) -> Result<()> {
        match action {
            "docker-up" => self.bootstrap(),
            "check" => self.check_image(),
            "up" => {
                self.ready()?;
                self.check_image()?;
                self.provision()?;
                if self.results.join("native-control-case").exists() {
                    history::verify_all(self)?;
                } else {
                    scenarios::scenario(
                        self,
                        "healthy",
                        setting("CONTROL_OBJECTS", 32, 1, 10000)?,
                    )?;
                }
                Ok(())
            }
            "test" => {
                let owner = self.ready()?;
                let before = crate::resources::cgroups(self)?;
                let proof = history::verify_all(self)?;
                let after = crate::resources::cgroups(self)?;
                state::write_json_once(
                    &self.results.join(format!(
                        "native-current-verification-io-{}.json",
                        state::now()?
                    )),
                    &json!({"before":before,"after":after,"source_proof":proof,"generation":owner["generation"],"checkout_root":self.root,"docker_endpoint":self.endpoint}),
                )
            }
            "om-failover" | "datanode-loss" => {
                self.ready()?;
                history::verify_all(self)?;
                scenarios::scenario(self, action, setting("OBJECTS", 512, 256, 10000)?)
            }
            "replica-check" => {
                self.ready()?;
                topology::replica_check(self)
            }
            "rolling-restart" => {
                self.ready()?;
                scenarios::rolling(self)
            }
            "down" => {
                self.ready()?;
                let proof = history::verify_all(self)?;
                state::replace_file(
                    &self.results.join("native-verified-teardown"),
                    proof.as_bytes(),
                )
            }
            "docker-down" => self.destroy(),
            "status" => {
                self.owner(false)?;
                println!("{}", self.compose(&["ps", "--all"], 30)?);
                Ok(())
            }
            "preserve-stop" => {
                self.ready()?;
                let mut args = vec!["stop"];
                args.extend(&ROLES[1..]);
                self.compose(&args, 120)?;
                Ok(())
            }
            "recover-direct-memory" => crate::diagnostics::correction(self, false),
            "reconfigure-before-input" => crate::diagnostics::correction(self, true),
            "finish-tasks" => crate::diagnostics::finish_tasks(self),
            _ => Err(format!("Unknown action {action}").into()),
        }
    }
    pub(crate) fn bootstrap(&self) -> Result<()> {
        state::real_tree(&self.results.join("native-ownership.json"), true)?;
        if self.results.join("native-ownership.json").exists() {
            self.ready()?;
            return Ok(());
        }
        for name in ["bootstrap-intent.json", "teardown-intent.json"] {
            if self.results.join(name).exists() {
                return Err(
                    "Incomplete lifecycle intent; inspect before starting a new generation".into(),
                );
            }
        }
        if self.results.join("ownership.json").exists() || self.results.join("cases").exists() {
            return Err("Original Python lifecycle state exists; complete its verified cleanup before a native generation".into());
        }
        reject_orphan_state(&self.results)?;
        self.compose_preflight()?;
        for kind in ["container", "volume", "network"] {
            if !self.names(kind, true)?.is_empty() {
                return Err("Unreceipted native project resources; no adoption".into());
            }
        }
        for role in &ROLES[1..] {
            if !self.absent("volume", &format!("{}_{role}", self.project))? {
                return Err("Fresh-start volume name collision".into());
            }
        }
        if !self.absent("network", &format!("{}_lab", self.project))? {
            return Err("Fresh-start network name collision".into());
        }
        let input = inputs(&self.root)?;
        let generation = state::unique_name()?;
        state::write_json_once(
            &self.results.join("bootstrap-intent.json"),
            &json!({"project":self.project,"generation":generation,"inputs":input,"checkout_root":self.root,"docker_endpoint":self.endpoint}),
        )?;
        let anonymous = self.root.join(".build/anonymous-docker");
        success(
            self.docker(
                &[
                    "--config",
                    anonymous.to_str().ok_or("anonymous path")?,
                    "pull",
                    IMAGE,
                ],
                900,
            )?,
            "pull pinned public Ozone",
        )?;
        let mut a = vec!["create", "init-storage"];
        a.extend(&ROLES[1..]);
        self.compose(&a, 180)?;
        let created = capture_inventory(self)?;
        state::write_json_once(
            &self.results.join("native-bootstrap-created.json"),
            &json!({"checkout_root":self.root,"docker_endpoint":self.endpoint,"generation":generation,"inventory":created}),
        )?;
        let mut a = vec!["up", "--detach"];
        a.extend(&ROLES[1..]);
        self.compose(&a, 180)?;
        let inventory = capture_inventory(self)?;
        if inventory["volumes"] != created["volumes"]
            || inventory["networks"] != created["networks"]
        {
            return Err("Bootstrap changed persistent resource identity".into());
        }
        for role in ROLES {
            if inventory["containers"][role]["Id"] != created["containers"][role]["Id"] {
                return Err("Bootstrap replaced a created role unexpectedly".into());
            }
        }
        state::real_tree(&self.results.join("native-state"), true)?;
        fs::create_dir_all(self.results.join("native-state"))?;
        let workload = self.build_image()?;
        let owner = json!({"project":self.project,"root":self.root,"docker_endpoint":self.endpoint,"generation":generation,"inventory":inventory,"inputs":input,"workload_image":workload,"controller_source":controller_source(&self.root)?});
        state::write_json_once(&self.results.join("native-ownership.json"), &owner)?;
        let until = std::time::Instant::now() + Duration::from_secs(240);
        loop {
            self.runner.check()?;
            let mut okay = true;
            for role in ["om1", "om2", "om3", "scm1", "scm2", "scm3"] {
                let port = if role.starts_with("om") {
                    "9862"
                } else {
                    "9860"
                };
                if self
                    .tool(
                        "admin",
                        &["bash", "-ec", &format!("nc -z -w 1 {role} {port}")],
                        15,
                    )
                    .is_err()
                {
                    okay = false;
                    break;
                }
            }
            // Membership readback, not 'running', gates a completed bootstrap.
            if okay
                && let Ok(raw) = self.admin(&[
                    "admin",
                    "om",
                    "roles",
                    "--service-id",
                    "omservice",
                    "--json",
                ])
                && let Ok(v) = serde_json::from_str(&raw)
                && topology::om_roles(&v).is_ok()
            {
                break;
            }
            if std::time::Instant::now() >= until {
                return Err("Native bootstrap readiness deadline".into());
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let header = json!({"generation":owner["generation"],"environment":self.api("/info")?,"cotenancy":self.names("container",false)?,"source":owner["controller_source"],"scope":"Functional/recovery controller migration; host controller CPU/memory and setup-only time series unmeasured; no new comparative benchmark"});
        state::write_json_once(&self.results.join("native-header.json"), &header)?;
        state::remove(&self.results.join("bootstrap-intent.json"))?;
        Ok(())
    }
    pub(crate) fn build_image(&self) -> Result<String> {
        self.compose(&["build", "verifier"], 1800)?;
        let tag = format!("{}-workload:local", self.project);
        let image = self.inspect("image", &tag)?;
        let id = image["Id"]
            .as_str()
            .ok_or("immutable workload image")?
            .to_owned();
        let observed = success(
            self.docker(
                &[
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--pull",
                    "never",
                    &id,
                    "source",
                ],
                30,
            )?,
            "workload embedded source",
        )?;
        if observed.trim() != workload_manifest(&self.root)?.trim() {
            return Err("Native workload image source mismatch".into());
        }
        state::write_once(
            &self.results.join("native-image-source.sha256"),
            observed.as_bytes(),
        )?;
        Ok(id)
    }
    pub(crate) fn check_image(&self) -> Result<()> {
        let owner = self.ready()?;
        let id = owner["workload_image"].as_str().ok_or("workload image")?;
        let observed = success(
            self.docker(
                &[
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--pull",
                    "never",
                    id,
                    "source",
                ],
                30,
            )?,
            "workload embedded source",
        )?;
        if observed.trim() != workload_manifest(&self.root)?.trim() {
            return Err("Workload source/image drift".into());
        }
        controller_source(&self.root)?;
        Ok(())
    }
    pub(crate) fn provision(&self) -> Result<()> {
        let buckets: Value = serde_json::from_str(&self.admin(&["sh", "bucket", "list", "/s3v"])?)?;
        if !buckets
            .as_array()
            .ok_or("bucket list")?
            .iter()
            .any(|v| v["name"] == "ozone-lab")
        {
            self.admin(&[
                "sh",
                "bucket",
                "create",
                "--layout",
                "obs",
                "--type",
                "RATIS",
                "--replication",
                "THREE",
                "/s3v/ozone-lab",
            ])?;
        }
        let bucket: Value =
            serde_json::from_str(&self.admin(&["sh", "bucket", "info", "/s3v/ozone-lab"])?)?;
        if bucket["bucketLayout"] != "OBJECT_STORE"
            || bucket["replicationConfig"]["replicationFactor"] != "THREE"
            || bucket["replicationConfig"]["replicationType"] != "RATIS"
        {
            return Err("Native bucket contract mismatch".into());
        }
        state::write_json_once(
            &self
                .results
                .join(format!("native-effective-bucket-{}.json", state::now()?)),
            &bucket,
        )?;
        for role in &ROLES[1..] {
            let text = self.compose(
                &["exec", "-T", role, "cat", "/etc/hadoop/ozone-site.xml"],
                30,
            )?;
            state::write_once(
                &self
                    .results
                    .join(format!("native-effective-{role}-{}.xml", state::now()?)),
                text.as_bytes(),
            )?;
        }
        Ok(())
    }
}

pub fn setting(name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n = std::env::var(name).map_or(Ok(default), |s| s.parse::<u64>())?;
    if !(min..=max).contains(&n) {
        return Err(format!("{name} must be {min}..={max}").into());
    }
    Ok(n)
}

/// Completed cleanup moves these generation-owned sources into native-retired.
/// Without an owner, any surviving active entry requires explicit inspection;
/// absence of daemon labels does not authorize replacing its witness history.
fn reject_orphan_state(results: &std::path::Path) -> Result<()> {
    for name in [
        "native-state",
        "native-case-inventory.json",
        "native-header.json",
        "native-tasks",
        "native-bootstrap-created.json",
        "native-image-source.sha256",
        "native-control-case",
        "native-verified-teardown",
        "configuration-intent.json",
    ] {
        match fs::symlink_metadata(results.join(name)) {
            Ok(_)=>return Err(format!("Unreceipted native lifecycle state {name}; inspect original journals and ownership before creating resources").into()),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            Err(e)=>return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orphaned_native_state_blocks_bootstrap_before_resource_calls() -> Result<()> {
        for name in [
            "native-state",
            "native-case-inventory.json",
            "native-header.json",
            "native-tasks",
            "native-bootstrap-created.json",
            "native-image-source.sha256",
            "native-control-case",
            "native-verified-teardown",
            "configuration-intent.json",
        ] {
            let root = state::test_directory("orphan-bootstrap")?;
            let lab = Lab::fixture(
                root.clone(),
                "#!/bin/sh\nprintf '%s\n' \"$*\" >> calls\nexit 99\n",
            )?;
            let path = lab.results.join(name);
            if name == "native-state" || name == "native-tasks" {
                fs::create_dir(&path)?;
                fs::write(path.join("witness"), b"original ACK")?;
            } else {
                fs::write(&path, b"original receipt")?;
            }
            let error = lab
                .bootstrap()
                .expect_err("An orphan must block fresh creation");
            assert!(
                error
                    .to_string()
                    .contains("Unreceipted native lifecycle state"),
                "{error}"
            );
            assert!(
                !root.join("calls").exists(),
                "Orphan preflight must precede even native inventory calls"
            );
            assert!(!lab.results.join("bootstrap-intent.json").exists());
            if path.is_dir() {
                assert_eq!(fs::read(path.join("witness"))?, b"original ACK");
            } else {
                assert_eq!(fs::read(&path)?, b"original receipt");
            }
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
    #[test]
    fn retained_completed_generations_do_not_block_a_fresh_lifecycle() -> Result<()> {
        let root = state::test_directory("retired-bootstrap")?;
        fs::create_dir_all(root.join("native-retired/previous/native-state/cases"))?;
        fs::write(
            root.join("native-last-cleanup.json"),
            b"completed generation pointer",
        )?;
        reject_orphan_state(&root)?;
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
