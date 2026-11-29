use crate::{
    Result, checks,
    command::{self, Engine, IMAGE, ROLES},
    ownership::{self, Inventory},
    source, state,
    teardown::Intent,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{Instant, sleep};

pub struct Lab {
    engine: Engine,
    results: PathBuf,
}

impl Lab {
    pub fn new(engine: Engine) -> Self {
        Self {
            results: engine.root.join("results"),
            engine,
        }
    }

    pub async fn run(&self, action: &str) -> Result<()> {
        if action != "docker-down" && self.results.join("teardown.json").exists() {
            return Err(
                "Teardown is in progress; resume make docker-down before any setup or workload"
                    .into(),
            );
        }
        if self.results.join("setup-pending.json").exists() {
            return Err("Setup was interrupted; inspect its pending receipt and native resources before manual reconciliation".into());
        }
        match action {
            "docker-up" => self.docker_up().await,
            "up" => self.up().await,
            "test" => {
                self.verify().await?;
                Ok(())
            }
            "down" => state::write_once(
                &self.results.join("verified-down"),
                self.verify().await?.as_bytes(),
            ),
            "docker-down" => self.destroy().await,
            "status" => {
                self.owner().await?;
                println!("{}", self.engine.compose(&["ps", "--all"]).await?);
                Ok(())
            }
            _ => Err(format!("Unknown lifecycle action {action:?}").into()),
        }
    }

    async fn owner(&self) -> Result<BTreeMap<String, String>> {
        let receipt =
            state::read_json::<BTreeMap<String, String>>(&self.results.join("owner.json"))?;
        checks::owned_roles(&receipt)?;
        for (role, id) in &receipt {
            let actual = self
                .engine
                .compose(&["ps", "--all", "--quiet", role])
                .await?;
            if actual != *id {
                return Err(format!("Container differs from owned receipt for {role}").into());
            }
        }
        let inventory = Inventory::read(&self.results.join("infrastructure.json"))?;
        if inventory.containers != receipt {
            return Err("Infrastructure and role ownership receipts disagree".into());
        }
        inventory.verify(&self.engine, false).await?;
        Ok(receipt)
    }

    async fn reject_unreceipted_resources(&self) -> Result<()> {
        ownership::reject_collisions(&self.engine).await
    }

    async fn docker_up(&self) -> Result<()> {
        let original = if self.results.join("owner.json").exists() {
            Some(self.owner().await?)
        } else {
            self.reject_unreceipted_resources().await?;
            if self.results.join("infrastructure.json").exists() {
                return Err(
                    "Orphaned infrastructure receipt; inspect before creating resources".into(),
                );
            }
            if self.results.join("cleanup-complete.json").exists() {
                let previous: Intent =
                    state::read_json(&self.results.join("cleanup-complete.json"))?;
                previous.validate_source(&self.results)?;
                fs::remove_file(self.results.join("cleanup-complete.json"))?;
            }
            None
        };
        let expected = source::materialize(&self.engine.root)?;
        let args = [
            "run",
            "--pull",
            "never",
            "--rm",
            "--network",
            "none",
            &self.engine.workload_image,
            "source",
        ];
        let mut cached = self.engine.docker(&args, Duration::from_secs(30)).await?;
        if !cached.status.success() || cached.stdout != expected.as_bytes() {
            self.engine.compose(&["build", "workload"]).await?;
            cached = self.engine.docker(&args, Duration::from_secs(30)).await?;
        }
        if !cached.status.success() || cached.stdout != expected.as_bytes() {
            return Err(
                "Built workload source differs from the materialized Docker context".into(),
            );
        }
        command::successful(
            self.engine
                .docker(&["pull", IMAGE], Duration::from_secs(300))
                .await?,
            "pull pinned Ozone image",
        )?;
        let mut create = vec!["create"];
        create.extend(ROLES);
        state::write_json_once(
            &self.results.join("setup-pending.json"),
            &json!({"project":self.engine.project,"action":"create/start native roles"}),
        )?;
        self.engine.compose(&create).await?;
        let mut receipt = BTreeMap::new();
        for role in ROLES {
            receipt.insert(
                role.to_owned(),
                self.engine
                    .compose(&["ps", "--all", "--quiet", role])
                    .await?,
            );
        }
        checks::owned_roles(&receipt)?;
        if original.is_some_and(|old| old != receipt) {
            return Err("Setup recreated a receipted role; inspect retained state".into());
        }
        let inventory = Inventory::capture(&self.engine, receipt.clone()).await?;
        state::write_json_once(&self.results.join("infrastructure.json"), &inventory)?;
        state::write_json_once(&self.results.join("owner.json"), &receipt)?;
        let mut start = vec!["up", "--detach"];
        start.extend(ROLES);
        self.engine.compose(&start).await?;
        self.wait_ready().await?;
        fs::remove_file(self.results.join("setup-pending.json"))?;
        fs::File::open(&self.results)?.sync_all()?;
        Ok(())
    }

    async fn wait_ready(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let attempt = async {
                let nodes: Vec<Value> = serde_json::from_str(
                    &self
                        .engine
                        .admin(&["admin", "datanode", "list", "--json"])
                        .await?,
                )?;
                self.engine.admin(&["sh", "volume", "list"]).await?;
                let gateway = self
                    .engine
                    .compose_output(&["exec", "-T", "gateway", "nc", "-z", "localhost", "8333"])
                    .await?;
                Ok::<bool, Box<dyn std::error::Error + Send + Sync>>(
                    nodes.len() == 1
                        && nodes[0]["healthState"] == "HEALTHY"
                        && gateway.status.success(),
                )
            }
            .await;
            if matches!(attempt, Ok(true)) {
                return Ok(());
            }
            if self.results.join("pending-tool.json").exists() {
                return Err(format!(
                    "Readiness tool interrupted; preserve its pending receipt; {attempt:?}"
                )
                .into());
            }
            if Instant::now() >= deadline {
                return Err(format!("Native services did not become ready; state preserved; last result: {attempt:?}").into());
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn up(&self) -> Result<()> {
        self.owner().await?;
        if self.results.join("case").exists() {
            self.verify().await?;
            return Ok(());
        }
        if self.results.join("cases").exists()
            && fs::read_dir(self.results.join("cases"))?.next().is_some()
        {
            return Err("Existing unreceipted corpus; inspect before creating another case".into());
        }
        let buckets: Vec<Value> =
            serde_json::from_str(&self.engine.admin(&["sh", "bucket", "list", "/s3v"]).await?)?;
        if !buckets.iter().any(|bucket| bucket["name"] == "ozone-lab") {
            self.engine
                .admin(&[
                    "sh",
                    "bucket",
                    "create",
                    "--layout",
                    "obs",
                    "--type",
                    "RATIS",
                    "--replication",
                    "ONE",
                    "/s3v/ozone-lab",
                ])
                .await?;
        }
        let bucket = self
            .engine
            .admin(&["sh", "bucket", "info", "/s3v/ozone-lab"])
            .await?;
        checks::bucket(&serde_json::from_str(&bucket)?)?;
        fs::write(
            self.results.join("effective-bucket.json"),
            format!("{bucket}\n"),
        )?;
        let name = self.engine.workload(&["init", "10", "1024"]).await?;
        checks::run_name(&name)?;
        state::write_once(&self.results.join("case"), name.as_bytes())?;
        state::write_once(
            &self
                .results
                .join("cases")
                .join(&name)
                .join("release-writer"),
            &[],
        )?;
        self.engine.workload(&["writer", &name, "0"]).await?;
        self.verify().await?;
        Ok(())
    }

    async fn verify(&self) -> Result<String> {
        self.owner().await?;
        let name = fs::read_to_string(self.results.join("case"))?;
        let name = name.trim();
        checks::run_name(name)?;
        let directory = self.results.join("cases").join(name);
        let fixture = state::read_json(&directory.join("fixture.json"))?;
        let done = state::read_json(&directory.join("writer-done.json"))?;
        checks::complete_writer(name, &fixture, &done)?;
        let before = verification_files(&directory)?;
        let proof = state::witness_hash(&directory)?;
        self.engine.workload(&["verify", name]).await?;
        let created = verification_files(&directory)?
            .difference(&before)
            .cloned()
            .collect::<Vec<_>>();
        if created.len() != 1 {
            return Err("Verifier did not produce exactly one fresh readback result".into());
        }
        checks::exact_readback(&state::read_json(&created[0])?)?;
        if state::witness_hash(&directory)? != proof {
            return Err("Source witnesses changed during full-body verification".into());
        }
        println!("Verified 10 acknowledged objects / 10,240 logical value bytes");
        Ok(proof)
    }

    async fn destroy(&self) -> Result<()> {
        let pending = self.results.join("teardown.json");
        if !pending.exists() && self.results.join("cleanup-complete.json").exists() {
            let completed: Intent = state::read_json(&self.results.join("cleanup-complete.json"))?;
            completed.validate_source(&self.results)?;
            completed.inventory.verify(&self.engine, true).await?;
            self.reject_unreceipted_resources().await?;
            return completed.finish(&self.results, &self.engine.root.join("reports/SMOKE.json"));
        }
        let intent = if pending.exists() {
            state::read_json::<Intent>(&pending)?
        } else {
            self.owner().await?;
            let proof = self.verify().await?;
            if proof != fs::read_to_string(self.results.join("verified-down"))? {
                return Err("Witnesses changed after final verification".into());
            }
            Intent::reserve(
                &self.results,
                Inventory::read(&self.results.join("infrastructure.json"))?,
                proof,
            )?
        };
        intent.validate_source(&self.results)?;
        intent.inventory.verify(&self.engine, true).await?;
        // Delete only identities in the frozen receipt. Never use remove-orphans
        // or let Compose rediscover named resources after an interrupted cleanup.
        let present = ownership::project_ids(&self.engine, "container").await?;
        for id in intent
            .inventory
            .containers
            .values()
            .filter(|id| present.contains(*id))
        {
            command::successful(
                self.engine
                    .docker(&["container", "rm", "--force", id], Duration::from_secs(90))
                    .await?,
                "remove owned container",
            )?;
        }
        for (kind, expected) in [
            ("volume", &intent.inventory.volumes),
            ("network", &intent.inventory.networks),
        ] {
            let present = ownership::project_ids(&self.engine, kind).await?;
            for (name, identity) in expected {
                if present.contains(name) {
                    intent.inventory.verify(&self.engine, true).await?;
                    let target = if kind == "network" {
                        identity["Id"].as_str().ok_or("Missing network ID")?
                    } else {
                        name
                    };
                    command::successful(
                        self.engine
                            .docker(&[kind, "rm", target], Duration::from_secs(30))
                            .await?,
                        "remove exact owned resource",
                    )?;
                }
            }
        }
        intent.inventory.verify(&self.engine, true).await?;
        self.reject_unreceipted_resources().await?;
        intent.archive_sources(&self.results)?;
        intent.finish(&self.results, &self.engine.root.join("reports/SMOKE.json"))
    }
}

fn verification_files(directory: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Invalid report filename")?;
        if name.starts_with("verify-") && name.ends_with(".json") && path.is_file() {
            files.insert(path);
        }
    }
    Ok(files)
}
