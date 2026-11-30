mod evidence;
mod process;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use evidence::{ROLES, Resources, SERVICES, Teardown};
use process::Runner;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PROJECT: &str = "pinot-single-node";
const PINOT: &str = "apachepinot/pinot:1.6.0@sha256:922d95a946546b377e9e7a8c208e138bdc91c904d2d6397a89a64a6593c03915";
const ZOOKEEPER: &str =
    "zookeeper:3.9.7@sha256:23f7fe549a6be53e39f9bf90cfa82542b4c7df8e8a19374ce4f3625cd11fa86b";

struct Lab {
    root: PathBuf,
    runner: Runner,
    project: String,
    docker_executable: PathBuf,
}

#[derive(Default)]
struct GlobalNames {
    containers: BTreeMap<String, String>,
    networks: BTreeMap<String, Vec<String>>,
    volumes: BTreeSet<String>,
}

impl GlobalNames {
    fn require_unoccupied(&self, project: &str) -> Result<()> {
        if SERVICES
            .iter()
            .any(|role| self.containers.contains_key(&format!("{project}-{role}-1")))
            || ["add-table", "ingestion"]
                .iter()
                .any(|task| self.containers.contains_key(&format!("{project}-{task}")))
            || ["zk-data", "zk-log", "controller", "server", "generated"]
                .iter()
                .any(|volume| self.volumes.contains(&format!("{project}_{volume}")))
            || self.networks.contains_key(&format!("{project}_lab"))
        {
            return Err(
                "unowned expected resource name already exists; refusing fresh creation".into(),
            );
        }
        Ok(())
    }

    fn validate(&self, owner: &Resources, labelled: &Resources, project: &str) -> Result<()> {
        for (role, id) in &owner.containers {
            let name = format!("{project}-{role}-1");
            if self
                .containers
                .get(&name)
                .is_some_and(|actual| actual != id)
                || self.containers.values().any(|actual| actual == id)
                    != (labelled.containers.get(role) == Some(id))
            {
                return Err("owned container name/ID replaced or ownership labels changed".into());
            }
        }
        for (name, created) in &owner.volumes {
            if self.volumes.contains(name) != (labelled.volumes.get(name) == Some(created)) {
                return Err("owned volume name replaced or ownership labels changed".into());
            }
        }
        for (name, id) in &owner.networks {
            if self
                .networks
                .get(name)
                .is_some_and(|ids| ids.len() != 1 || ids[0] != *id)
                || self.networks.values().flatten().any(|actual| actual == id)
                    != (labelled.networks.get(name) == Some(id))
            {
                return Err("owned network name/ID replaced or ownership labels changed".into());
            }
        }
        Ok(())
    }
}

impl Lab {
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn docker(&self, args: &[&str]) -> Result<String> {
        self.runner.run(
            self.docker_executable
                .to_str()
                .ok_or("non-UTF8 Docker executable")?,
            args,
            Duration::from_secs(300),
        )
    }

    fn compose(&self, args: &[&str]) -> Result<String> {
        let file = self.path("compose.yaml");
        let mut command = vec![
            "compose",
            "--project-name",
            &self.project,
            "--file",
            file.to_str().ok_or("non-UTF8 root")?,
        ];
        command.extend(args);
        self.docker(&command)
    }

    fn inventory(&self) -> Result<Resources> {
        let mut found = Resources {
            containers: BTreeMap::new(),
            volumes: BTreeMap::new(),
            networks: BTreeMap::new(),
        };
        for resource in ["container", "volume", "network"] {
            let filter = format!("label=com.docker.compose.project={}", self.project);
            let mut args = vec![resource, "ls", "--filter", &filter, "--quiet"];
            if resource == "container" {
                args.extend(["--all", "--no-trunc"]);
            }
            if resource == "network" {
                args.push("--no-trunc");
            }
            for identity in self.docker(&args)?.split_whitespace() {
                let items: Vec<Value> =
                    serde_json::from_str(&self.docker(&[resource, "inspect", identity])?)?;
                if items.len() != 1 {
                    return Err("ambiguous Docker inspection".into());
                }
                let item = &items[0];
                let labels = if resource == "container" {
                    &item["Config"]["Labels"]
                } else {
                    &item["Labels"]
                };
                if labels["com.docker.compose.project"] != self.project {
                    return Err("resource project identity changed".into());
                }
                match resource {
                    "container" => {
                        if labels["com.docker.compose.project.working_dir"].as_str()
                            != self.root.to_str()
                        {
                            return Err("container belongs to another checkout".into());
                        }
                        let service = labels["com.docker.compose.service"]
                            .as_str()
                            .ok_or("missing service label")?;
                        if !SERVICES.contains(&service) {
                            return Err("unrecognized project container".into());
                        }
                        let id = item["Id"].as_str().ok_or("missing container identity")?;
                        if found.containers.insert(service.into(), id.into()).is_some() {
                            return Err(
                                "multiple containers for one service; inspect retained evidence"
                                    .into(),
                            );
                        }
                    }
                    "volume" => {
                        let name = item["Name"].as_str().ok_or("missing volume name")?;
                        if !["zk-data", "zk-log", "controller", "server", "generated"]
                            .iter()
                            .any(|v| name == format!("{}_{v}", self.project))
                        {
                            return Err("unrecognized project volume".into());
                        }
                        found.volumes.insert(
                            name.into(),
                            item["CreatedAt"]
                                .as_str()
                                .ok_or("missing volume creation identity")?
                                .into(),
                        );
                    }
                    "network" => {
                        if item["Name"] != format!("{}_lab", self.project) {
                            return Err("unrecognized project network".into());
                        }
                        found.networks.insert(
                            item["Name"].as_str().unwrap().into(),
                            item["Id"]
                                .as_str()
                                .ok_or("missing network identity")?
                                .into(),
                        );
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(found)
    }

    fn owner(&self) -> Result<Resources> {
        let owner: Resources = evidence::read(&self.path("results/owner"))?;
        owner.validate_complete()?;
        if owner != self.remaining(&owner)? {
            return Err("resources differ from the immutable owned receipt".into());
        }
        Ok(owner)
    }

    fn remaining(&self, owner: &Resources) -> Result<Resources> {
        let actual = self.inventory()?;
        if !owner.accepts_remaining(&actual) {
            return Err("unknown or replaced labelled resource".into());
        }
        self.global_names()?
            .validate(owner, &actual, &self.project)?;
        Ok(actual)
    }

    fn global_names(&self) -> Result<GlobalNames> {
        // Label filters alone cannot distinguish absence from an unlabelled
        // replacement. Enumerate only global names/IDs, then compare every
        // expected receipt identity before considering anything absent.
        let mut global = GlobalNames::default();
        for line in self
            .docker(&[
                "container",
                "ls",
                "--all",
                "--no-trunc",
                "--format",
                "[{{json .ID}},{{json .Names}}]",
            ])?
            .lines()
        {
            let (id, names): (String, String) = serde_json::from_str(line)?;
            for name in names.split(',') {
                if global.containers.insert(name.into(), id.clone()).is_some() {
                    return Err("duplicate global container name".into());
                }
            }
        }
        for line in self
            .docker(&[
                "network",
                "ls",
                "--no-trunc",
                "--format",
                "[{{json .ID}},{{json .Name}}]",
            ])?
            .lines()
        {
            let (id, name): (String, String) = serde_json::from_str(line)?;
            global.networks.entry(name).or_default().push(id);
        }
        for line in self
            .docker(&["volume", "ls", "--format", "{{json .Name}}"])?
            .lines()
        {
            global.volumes.insert(serde_json::from_str(line)?);
        }
        Ok(global)
    }

    fn http(&self, path: &str, body: Option<Value>, method: &str) -> Result<Value> {
        let mut args = vec![
            "exec",
            "-T",
            "controller",
            "curl",
            "--max-time",
            "10",
            "-fsS",
            "-X",
            method,
            "-H",
            "Content-Type: application/json",
        ];
        let data = body.map(|v| v.to_string());
        if let Some(data) = &data {
            args.extend(["--data", data]);
        }
        let url = format!("http://{path}");
        args.push(&url);
        let text = self.compose(&args)?;
        match serde_json::from_str(&text) {
            Ok(value) => Ok(value),
            Err(_) if path.ends_with("/health") => Ok(Value::String(text)),
            Err(error) => Err(error.into()),
        }
    }

    fn verify(&self) -> Result<()> {
        let original: evidence::SetupIntent =
            evidence::read(&self.path("results/setup-intent.json"))?;
        if original != self.setup_intent()? {
            return Err(
                "verification source/ownership changed since setup; preserve original witnesses"
                    .into(),
            );
        }
        self.owner()?;
        let expected = evidence::expected_rows(&self.path("deploy/orders.csv"))?;
        let start = Instant::now();
        loop {
            let response = self.http("broker:8099/query/sql", Some(json!({"sql":"SELECT order_id, customer, amount FROM orders ORDER BY order_id LIMIT 10"})), "POST")?;
            if evidence::correct(&response, &expected) {
                evidence::record_verification(&self.path("results"), &response)?;
                println!("Verified every field of all three input rows");
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(60) {
                return Err(format!("exact input/output mismatch: {response}").into());
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn start(&self) -> Result<()> {
        if self.path("results/owner").exists() {
            self.owner()?;
        } else if self.inventory()?
            != (Resources {
                containers: BTreeMap::new(),
                volumes: BTreeMap::new(),
                networks: BTreeMap::new(),
            })
        {
            return Err("unreceipted project resources; inspect retained state".into());
        }
        if !self.path("results/owner").exists() {
            self.global_names()?.require_unoccupied(&self.project)?;
        }
        self.docker(&["pull", PINOT])?;
        self.docker(&["pull", ZOOKEEPER])?;
        if !self.path("results/owner").exists() {
            self.global_names()?.require_unoccupied(&self.project)?;
            // Materialize the admin's generated volume before sealing ownership.
            // Its ordinary service container stays stopped; one-shot runs use --rm.
            self.compose(&[
                "--profile",
                "tools",
                "create",
                "zookeeper",
                "controller",
                "broker",
                "server",
                "admin",
            ])?;
            let owner = self.inventory()?;
            owner.validate_complete()?;
            evidence::seal(&self.path("results/owner"), &owner)?;
        }
        let mut args = vec!["up", "--detach"];
        args.extend(ROLES);
        self.compose(&args)?;
        self.owner()?;
        await_readiness(&self.runner, || -> Result<()> {
            self.http("controller:9000/health", None, "GET")?;
            self.http("broker:8099/health", None, "GET")?;
            let inventory = self.http("controller:9000/instances", None, "GET")?;
            let instances = inventory["instances"]
                .as_array()
                .ok_or("missing native inventory")?;
            if instances
                .iter()
                .filter(|n| n.as_str().is_some_and(|s| s.starts_with("Server_")))
                .count()
                != 1
            {
                return Err("expected exactly one native server".into());
            }
            Ok(())
        })
    }

    fn setup_intent(&self) -> Result<evidence::SetupIntent> {
        Ok(evidence::SetupIntent {
            sources: [
                "deploy/orders.csv",
                "deploy/schema.json",
                "deploy/table.json",
                "deploy/job.yaml",
            ]
            .iter()
            .map(|name| Ok(((*name).to_owned(), evidence::digest(&self.path(name))?)))
            .collect::<Result<_>>()?,
            ownership_sha256: evidence::digest(&self.path("results/owner"))?,
        })
    }

    fn setup(&self) -> Result<()> {
        self.owner()?;
        let tables = self.http("controller:9000/tables", None, "GET")?;
        let table = tables["tables"]
            .as_array()
            .ok_or("missing native table inventory")?
            .contains(&json!("orders"));
        let intent_path = self.path("results/setup-intent.json");
        let intent = self.setup_intent()?;
        let owned_setup = intent_path.exists();
        if owned_setup && evidence::read::<evidence::SetupIntent>(&intent_path)? != intent {
            return Err(
                "setup source/ownership changed; preserve existing ingestion evidence".into(),
            );
        }
        let mut states = Vec::new();
        for name in ["ingestion-started.json", "ingestion-complete.json"] {
            let path = self.path(&format!("results/{name}"));
            let exists = path.exists();
            if exists && evidence::read::<evidence::SetupIntent>(&path)? != intent {
                return Err("ingestion receipt differs from setup intent".into());
            }
            states.push(exists);
        }
        let action = evidence::setup_action(table, owned_setup, states[0], states[1])?;
        if !owned_setup {
            evidence::seal(&intent_path, &intent)?;
        }
        if action == evidence::SetupAction::CreateTable {
            let task = format!("{}-add-table", self.project);
            self.compose(&[
                "run",
                "--rm",
                "--no-deps",
                "--name",
                &task,
                "admin",
                "AddTable",
                "-schemaFile",
                "/input/schema.json",
                "-tableConfigFile",
                "/input/table.json",
                "-controllerHost",
                "controller",
                "-controllerPort",
                "9000",
                "-exec",
            ])?;
        }
        if matches!(
            action,
            evidence::SetupAction::CreateTable | evidence::SetupAction::Ingest
        ) {
            let task = format!("{}-ingestion", self.project);
            evidence::seal(&self.path("results/ingestion-started.json"), &intent)?;
            self.compose(&[
                "run",
                "--rm",
                "--no-deps",
                "--name",
                &task,
                "admin",
                "LaunchDataIngestionJob",
                "-jobSpecFile",
                "/input/job.yaml",
            ])?;
        }
        self.verify().map_err(|error| -> Box<dyn Error> { format!("ingestion is not independently verified: {error}; retain evidence and inspect the native admin job/table/segments; no ingestion replay was attempted").into() })?;
        if !states[1] {
            evidence::seal(&self.path("results/ingestion-complete.json"), &intent)?;
        }
        Ok(())
    }

    fn down(&self) -> Result<()> {
        let path = self.path("results/teardown-intent.json");
        let intent: Teardown = if path.exists() {
            evidence::read(&path)?
        } else {
            self.verify()?;
            let intent = Teardown {
                source_sha256: evidence::digest(&self.path("deploy/orders.csv"))?,
                resources: self.owner()?,
                archive: SystemTime::now()
                    .duration_since(UNIX_EPOCH)?
                    .as_nanos()
                    .to_string(),
            };
            evidence::seal(&path, &intent)?;
            intent
        };
        self.check_intent(&intent)?;
        self.owner()?;
        let tables = self.http("controller:9000/tables", None, "GET")?;
        if tables["tables"]
            .as_array()
            .ok_or("missing native table inventory")?
            .contains(&json!("orders"))
        {
            self.http("controller:9000/tables/orders?type=OFFLINE", None, "DELETE")?;
        }
        let proof = self.path("results/verified-down");
        if !proof.exists() {
            evidence::seal(&proof, &intent.source_sha256)?;
        }
        Ok(())
    }

    fn check_intent(&self, intent: &Teardown) -> Result<()> {
        intent.resources.validate_complete()?;
        if intent.archive.is_empty() || !intent.archive.bytes().all(|c| c.is_ascii_digit()) {
            return Err("invalid archive identity".into());
        }
        if intent.source_sha256 != evidence::digest(&self.path("deploy/orders.csv"))? {
            return Err("source changed after final verification".into());
        }
        self.remaining(&intent.resources)?;
        Ok(())
    }

    fn destroy(&self) -> Result<()> {
        let intent: Teardown = evidence::read(&self.path("results/teardown-intent.json"))?;
        self.check_intent(&intent)?;
        let proof: String = evidence::read(&retained_path(&self.root, &intent, "verified-down")?)?;
        if proof != intent.source_sha256 {
            return Err("final source proof differs from teardown intent".into());
        }
        let archive = self.path(&format!("results/retired/{}", intent.archive));
        evidence::real_tree(&archive, true)?;
        fs::create_dir_all(self.path("results/retired"))?;
        let reservation = evidence::reserve_archive(&archive, &intent, &self.path("results"))?;
        let remaining = self.remaining(&intent.resources)?;
        for id in remaining.containers.values() {
            self.remaining(&intent.resources)?;
            self.docker(&["container", "stop", "--time", "30", id])?;
            self.remaining(&intent.resources)?;
            self.docker(&["container", "rm", id])?;
        }
        for id in remaining.networks.values() {
            self.remaining(&intent.resources)?;
            self.docker(&["network", "rm", id])?;
        }
        for name in remaining.volumes.keys() {
            self.remaining(&intent.resources)?;
            self.docker(&["volume", "rm", name])?;
        }
        let empty = Resources {
            containers: BTreeMap::new(),
            volumes: BTreeMap::new(),
            networks: BTreeMap::new(),
        };
        if self.remaining(&intent.resources)? != empty {
            return Err("owned resources remain after teardown".into());
        }
        for (name, expected) in &reservation.files {
            if name == "teardown-intent.json" {
                continue;
            }
            let source = self.path(&format!("results/{name}"));
            let destination = archive.join(name);
            evidence::archive_file(&source, &destination, expected)?;
        }
        evidence::replace_report(
            &self.path(&format!("results/smoke-{}.json", intent.archive)),
            &serde_json::to_vec_pretty(&json!({
                "pinot":"1.6.0", "rows":3, "columns":3, "exact_fields":true,
                "benchmarked":false, "controller":"Rust deployment-controller",
                "compose_project":self.project,
                "namespace_strategy":"canonical checkout path SHA256 prefix (12 hex)",
                "reporting_controller_source_sha256":controller_sources(),
                "input_sha256":intent.source_sha256,
                "verification_captures_sha256":reservation.files.iter().filter(|(name,_)| name.starts_with("verified-") && name.ends_with(".json")).collect::<BTreeMap<_,_>>(),
                "evidence_archive":format!("results/retired/{}", intent.archive),
                "shape":"one Pinot server, controller, broker and ZooKeeper; no replication/HA"
            }))?,
        )?;
        evidence::archive_file(
            &self.path("results/teardown-intent.json"),
            &archive.join("teardown-intent.json"),
            &reservation.files["teardown-intent.json"],
        )?;
        Ok(())
    }
}

fn allowed(action: &str, pending: bool) -> bool {
    !pending || matches!(action, "down" | "docker-down" | "status")
}

fn await_readiness(runner: &Runner, mut probe: impl FnMut() -> Result<()>) -> Result<()> {
    let start = Instant::now();
    loop {
        runner.check_interruption()?;
        let ready = probe();
        runner.check_interruption()?; // interruption is not a readiness miss
        if ready.is_ok() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(180) {
            return Err(format!(
                "native readiness deadline; last error: {}",
                ready.unwrap_err()
            )
            .into());
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn project_name(root: &Path) -> Result<String> {
    let canonical = root.canonicalize()?;
    let digest = evidence::digest_bytes(
        canonical
            .to_str()
            .ok_or("non-UTF8 example path")?
            .as_bytes(),
    );
    Ok(format!("{PROJECT}-{}", &digest[..12]))
}

fn controller_sources() -> BTreeMap<&'static str, String> {
    // Bytes are embedded at compilation, so a later source edit cannot be
    // misattributed to an already running controller binary.
    [
        ("src/main.rs", include_bytes!("main.rs").as_slice()),
        ("src/evidence.rs", include_bytes!("evidence.rs").as_slice()),
        ("src/process.rs", include_bytes!("process.rs").as_slice()),
        ("Cargo.toml", include_bytes!("../Cargo.toml").as_slice()),
        ("Cargo.lock", include_bytes!("../Cargo.lock").as_slice()),
        ("../Makefile", include_bytes!("../../Makefile").as_slice()),
        (
            "scripts/build-guard.sh",
            include_bytes!("../scripts/build-guard.sh").as_slice(),
        ),
    ]
    .into_iter()
    .map(|(name, bytes)| (name, evidence::digest_bytes(bytes)))
    .collect()
}

fn retained_path(root: &Path, intent: &Teardown, name: &str) -> Result<PathBuf> {
    let active = root.join("results").join(name);
    let archived = root
        .join("results/retired")
        .join(&intent.archive)
        .join(name);
    match (active.exists(), archived.exists()) {
        (true, false) => Ok(active),
        (false, true) => Ok(archived),
        (true, true) => {
            use std::os::unix::fs::MetadataExt;
            let a = fs::symlink_metadata(&active)?;
            let b = fs::symlink_metadata(&archived)?;
            if a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino() {
                Ok(active)
            } else {
                Err(format!("ambiguous retained evidence {name}").into())
            }
        }
        _ => Err(format!("missing retained evidence {name}").into()),
    }
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("controller has no example root")?
        .canonicalize()?;
    evidence::real_tree(&root.join("results"), true)?;
    fs::create_dir_all(root.join("results"))?;
    let _lock = process::lock(&root.join("results/controller.lock"))?;
    let action = std::env::args().nth(1).ok_or("expected lifecycle action")?;
    let project = project_name(&root)?;
    if action == "project" {
        println!("{project}");
        return Ok(());
    }
    if !["docker-up", "up", "test", "down", "docker-down", "status"].contains(&action.as_str()) {
        return Err("unknown lifecycle action".into());
    }
    if !allowed(&action, root.join("results/teardown-intent.json").exists()) {
        return Err(
            "teardown is pending; finish down and docker-down before starting another lifecycle"
                .into(),
        );
    }
    let mut runner = Runner {
        captures: root.join(".build/controller-captures"),
        endpoint: None,
        directory: root.clone(),
        interrupted: process::interruption_flag()?,
    };
    let endpoint = runner.run(
        "docker",
        &[
            "context",
            "inspect",
            "--format",
            "{{(index .Endpoints \"docker\").Host}}",
        ],
        Duration::from_secs(15),
    )?;
    if !endpoint.starts_with("unix:///") {
        return Err("a local absolute Unix Docker endpoint is required".into());
    }
    runner.endpoint = Some(endpoint);
    let lab = Lab {
        root,
        runner,
        project,
        docker_executable: "docker".into(),
    };
    match action.as_str() {
        "docker-up" => lab.start(),
        "up" => lab.setup(),
        "test" => lab.verify(),
        "down" => lab.down(),
        "docker-down" => lab.destroy(),
        "status" => {
            lab.owner()?;
            println!("{}", lab.compose(&["ps"])?);
            Ok(())
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verification_refuses_changed_setup_sources_before_native_queries() {
        use std::sync::{Arc, atomic::AtomicBool};
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-verification-source-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("deploy")).unwrap();
        fs::create_dir(root.join("results")).unwrap();
        let files = [
            "deploy/orders.csv",
            "deploy/schema.json",
            "deploy/table.json",
            "deploy/job.yaml",
            "results/owner",
        ];
        for file in files {
            fs::write(root.join(file), b"original").unwrap();
        }
        let lab = Lab {
            root: root.clone(),
            project: "fixture".into(),
            docker_executable: root.join("must-not-be-executed"),
            runner: Runner {
                captures: root.join("captures"),
                directory: root.clone(),
                endpoint: Some("unix:///fixture".into()),
                interrupted: Arc::new(AtomicBool::new(false)),
            },
        };
        evidence::seal(
            &root.join("results/setup-intent.json"),
            &lab.setup_intent().unwrap(),
        )
        .unwrap();
        for file in files {
            fs::write(root.join(file), b"changed").unwrap();
            let error = lab.verify().unwrap_err().to_string();
            assert!(error.contains("changed since setup"), "{file}: {error}");
            assert!(!root.join("captures").exists());
            fs::write(root.join(file), b"original").unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unlabelled_volume_blocks_cleanup_and_fresh_creation() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, atomic::AtomicBool};
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-replacement-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("deploy")).unwrap();
        fs::create_dir(root.join("results")).unwrap();
        fs::write(root.join("deploy/orders.csv"), "original input").unwrap();
        fs::write(root.join("replacement.sentinel"), "unowned data").unwrap();
        fs::write(root.join("replacement-present"), "").unwrap();
        let project = "pinot-test";
        let resources = Resources {
            containers: SERVICES
                .iter()
                .enumerate()
                .map(|(i, name)| ((*name).into(), format!("{:064x}", i + 1)))
                .collect(),
            volumes: ["zk-data", "zk-log", "controller", "server", "generated"]
                .into_iter()
                .map(|name| (format!("{project}_{name}"), "original-created".into()))
                .collect(),
            networks: [(format!("{project}_lab"), "a".repeat(64))].into(),
        };
        let source = evidence::digest(&root.join("deploy/orders.csv")).unwrap();
        evidence::seal(
            &root.join("results/teardown-intent.json"),
            &Teardown {
                source_sha256: source.clone(),
                resources,
                archive: "123".into(),
            },
        )
        .unwrap();
        evidence::seal(&root.join("results/verified-down"), &source).unwrap();
        let fake = root.join("fake-docker");
        // The original resources have gone. A same-name volume with NO Compose
        // labels now exists. Any erroneous delete would destroy its sentinel.
        fs::write(
            &fake,
            r##"#!/bin/sh
set -eu
printf '%s\n' "$*" >> calls
case " $* " in
  *" --filter "*)
    if [ "$1" = volume ] && [ -f owned-volume-present ]; then printf 'pinot-test_server\n'; fi
    exit 0 ;;
  *" rm "*) rm replacement.sentinel; exit 0 ;;
esac
case "$1 $2" in
  "container ls"|"network ls") exit 0 ;;
  "volume ls")
    if [ -f replacement-present ] || [ -f owned-volume-present ]; then printf '"pinot-test_server"\n'; fi ;;
  "volume inspect") printf '[{"Name":"pinot-test_server","CreatedAt":"original-created","Labels":{"com.docker.compose.project":"pinot-test"}}]\n' ;;
  *) rm replacement.sentinel; exit 0 ;;
esac
"##,
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
        let lab = Lab {
            root: root.clone(),
            project: project.into(),
            docker_executable: fake,
            runner: Runner {
                captures: root.join("captures"),
                directory: root.clone(),
                endpoint: Some("unix:///isolated-test".into()),
                interrupted: Arc::new(AtomicBool::new(false)),
            },
        };
        let failure = lab.destroy().unwrap_err().to_string();
        assert!(failure.contains("volume name replaced"), "{failure}");
        assert!(
            lab.start()
                .unwrap_err()
                .to_string()
                .contains("unowned expected resource name")
        );
        assert_eq!(
            fs::read_to_string(root.join("replacement.sentinel")).unwrap(),
            "unowned data"
        );
        assert!(
            !fs::read_to_string(root.join("calls"))
                .unwrap()
                .lines()
                .any(|line| line.contains(" rm ") || line.starts_with("compose"))
        );
        // A retained ORIGINAL labelled volume would be deleted if cleanup
        // discovered a missing reserved query response only after native rm.
        fs::rename(
            root.join("replacement-present"),
            root.join("owned-volume-present"),
        )
        .unwrap();
        let intent: Teardown = evidence::read(&root.join("results/teardown-intent.json")).unwrap();
        evidence::seal(&root.join("results/owner"), &intent.resources).unwrap();
        evidence::seal(&root.join("results/verified.json"), &json!({"passed":true})).unwrap();
        evidence::seal(
            &root.join("results/verified-1.json"),
            &json!({"passed":true}),
        )
        .unwrap();
        fs::create_dir_all(root.join("results/retired")).unwrap();
        evidence::reserve_archive(
            &root.join("results/retired/123"),
            &intent,
            &root.join("results"),
        )
        .unwrap();
        fs::remove_file(root.join("results/verified-1.json")).unwrap();
        assert!(
            lab.destroy()
                .unwrap_err()
                .to_string()
                .contains("reserved evidence missing")
        );
        assert_eq!(
            fs::read_to_string(root.join("replacement.sentinel")).unwrap(),
            "unowned data"
        );
        assert!(
            !fs::read_to_string(root.join("calls"))
                .unwrap()
                .lines()
                .any(|line| line.contains(" rm ") || line.starts_with("compose"))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn readiness_interruption_exits_before_retries_or_additional_commands() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let flag = Arc::new(AtomicBool::new(false));
        let runner = Runner {
            captures: std::env::temp_dir().canonicalize().unwrap(),
            directory: std::env::temp_dir().canonicalize().unwrap(),
            endpoint: None,
            interrupted: flag.clone(),
        };
        let start = Instant::now();
        let mut calls = 0;
        let error = await_readiness(&runner, || {
            calls += 1;
            flag.store(true, Ordering::Relaxed);
            Err("interrupted native request".into())
        })
        .unwrap_err();
        assert!(error.to_string().contains("interrupted"));
        assert_eq!(calls, 1);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(
            await_readiness(&runner, || {
                calls += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn namespace_is_canonical_stable_and_checkout_scoped() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-names-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("first")).unwrap();
        fs::create_dir(root.join("second")).unwrap();
        symlink(root.join("first"), root.join("alias")).unwrap();
        let first = project_name(&root.join("first")).unwrap();
        assert_eq!(first, project_name(&root.join("first/.")).unwrap());
        assert_eq!(first, project_name(&root.join("alias")).unwrap());
        assert_ne!(first, project_name(&root.join("second")).unwrap());
        assert!(first.starts_with("pinot-single-node-"));
        assert_eq!(first.len(), "pinot-single-node-".len() + 12);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn teardown_guard_blocks_reloading_and_allows_fresh_lifecycle_after_archive() {
        for action in ["docker-up", "up", "test"] {
            assert!(!allowed(action, true));
            assert!(allowed(action, false));
        }
        for action in ["down", "docker-down", "status"] {
            assert!(allowed(action, true));
        }
    }
    #[test]
    fn fixture_is_exactly_three_independently_parsed_orders() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        assert_eq!(
            evidence::expected_rows(&root.join("deploy/orders.csv")).unwrap(),
            json!([[1, "alice", 125], [2, "bob", 250], [3, "alice", 375]])
        );
    }

    #[test]
    fn interrupted_archive_retains_access_to_final_source_proof() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-archive-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("results/retired/123")).unwrap();
        let intent = Teardown {
            archive: "123".into(),
            source_sha256: "proof".into(),
            resources: Resources {
                containers: BTreeMap::new(),
                volumes: BTreeMap::new(),
                networks: BTreeMap::new(),
            },
        };
        evidence::seal(&root.join("results/verified-down"), &"proof").unwrap();
        fs::rename(
            root.join("results/verified-down"),
            root.join("results/retired/123/verified-down"),
        )
        .unwrap();
        let path = retained_path(&root, &intent, "verified-down").unwrap();
        assert_eq!(evidence::read::<String>(&path).unwrap(), "proof");
        evidence::seal(&root.join("results/verified-down"), &"replacement").unwrap();
        assert!(retained_path(&root, &intent, "verified-down").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
