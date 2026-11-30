//! Pinned local kind transport and immutable cluster identity.
use crate::{
    Result,
    process::{Runner, success},
    source, state, tools,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};
pub const NAMESPACE: &str = "pinot-lab";
pub const NODE: &str =
    "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5";
#[derive(Clone)]
pub struct Lab {
    pub root: PathBuf,
    pub results: PathBuf,
    pub cluster: String,
    pub context: String,
    pub workers: [String; 3],
    pub runner: Runner,
    pub endpoint: String,
    pub programs: BTreeMap<String, PathBuf>,
    pub task_lock: std::sync::Arc<std::sync::Mutex<()>>,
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
        if !endpoint.starts_with("unix:///") || endpoint.contains(['\r', '\n', '\0']) {
            return Err("Only a local Unix Docker endpoint is allowed".into());
        }
        let cluster = crate::process::namespace(&root);
        let workers = [
            format!("{cluster}-worker"),
            format!("{cluster}-worker2"),
            format!("{cluster}-worker3"),
        ];
        let anonymous = root.join(".build/anonymous-docker");
        state::real_tree(&anonymous, true)?;
        fs::create_dir_all(&anonymous)?;
        state::replace_file(&anonymous.join("config.json"), b"{}\n")?;
        Ok(Self {
            results: root.join("results"),
            context: format!("kind-{cluster}"),
            cluster,
            workers,
            runner,
            endpoint,
            programs: BTreeMap::from([
                ("docker".into(), "docker".into()),
                ("kind".into(), "kind".into()),
                ("helm".into(), "helm".into()),
                ("kubectl".into(), root.join(".build/bin/kubectl")),
            ]),
            root,
            task_lock: Default::default(),
        })
    }
    pub fn kubeconfig(&self) -> PathBuf {
        self.results.join("native-kubeconfig")
    }
    fn command(&self, program: &str, args: &[&str]) -> Result<Command> {
        let mut c = Command::new(
            self.programs
                .get(program)
                .ok_or("Unknown owned native tool")?,
        );
        c.args(args);
        for (name, _) in std::env::vars_os() {
            let key = name.to_string_lossy();
            if key.starts_with("AWS_")
                || key.starts_with("DOCKER_")
                || key.starts_with("HELM_")
                || key.starts_with("KIND_")
                || key.starts_with("KUBE")
                || matches!(key.as_ref(), "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY")
            {
                c.env_remove(name);
            }
        }
        c.env("DOCKER_HOST", &self.endpoint)
            .env("DOCKER_CONFIG", self.root.join(".build/anonymous-docker"))
            .env("KIND_EXPERIMENTAL_PROVIDER", "docker")
            .env("KUBECONFIG", self.kubeconfig())
            .env("AWS_CONFIG_FILE", "/dev/null")
            .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
            .env("AWS_EC2_METADATA_DISABLED", "true");
        for (key, suffix) in [
            ("HELM_CACHE_HOME", "cache"),
            ("HELM_CONFIG_HOME", "config"),
            ("HELM_DATA_HOME", "data"),
        ] {
            let directory = self.root.join(".build/helm").join(suffix);
            if program == "helm" {
                state::real_tree(&directory, true)?;
                if directory.exists() && !directory.is_dir() {
                    return Err("Helm home must be an example-owned real directory".into());
                }
            }
            c.env(key, directory);
        }
        Ok(c)
    }
    pub fn output(
        &self,
        program: &str,
        args: &[&str],
        input: Option<&Path>,
        seconds: u64,
        recovery: bool,
    ) -> Result<std::process::Output> {
        let mut command = self.command(program, args)?;
        if recovery {
            return self.runner.run_recovery(&mut command, seconds);
        }
        if let Some(path) = input {
            self.runner.run_input(&mut command, seconds, path)
        } else {
            self.runner.run(&mut command, seconds)
        }
    }
    pub fn run(
        &self,
        program: &str,
        args: &[&str],
        input: Option<&Path>,
        seconds: u64,
    ) -> Result<String> {
        success(self.output(program, args, input, seconds, false)?, program)
    }
    pub fn json(&self, program: &str, args: &[&str], seconds: u64) -> Result<Value> {
        Ok(serde_json::from_str(
            &self.run(program, args, None, seconds)?,
        )?)
    }
    pub fn document(&self, name: &str, value: &Value) -> Result<PathBuf> {
        let directory = self.results.join("native-requests");
        state::real_tree(&directory, true)?;
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{name}-{}.json", state::unique_name()?));
        state::write_json_once(&path, value)?;
        Ok(path)
    }
    pub fn raw_kube(&self, args: &[&str], input: Option<&Path>, seconds: u64) -> Result<String> {
        let config = self.kubeconfig();
        state::regular(&config)?;
        let mut full = vec![
            "--kubeconfig",
            config.to_str().ok_or("kubeconfig")?,
            "--context",
            &self.context,
            "-n",
            NAMESPACE,
            "--request-timeout=20s",
        ];
        full.extend(args);
        self.run("kubectl", &full, input, seconds)
    }
    pub fn config_profile(&self) -> Result<Value> {
        let config = self.kubeconfig();
        let raw = self.json(
            "kubectl",
            &[
                "--kubeconfig",
                config.to_str().ok_or("kubeconfig")?,
                "--context",
                &self.context,
                "config",
                "view",
                "--raw",
                "--minify",
                "-o",
                "json",
            ],
            15,
        )?;
        let clusters = raw["clusters"]
            .as_array()
            .ok_or("Private kubeconfig clusters")?;
        let contexts = raw["contexts"]
            .as_array()
            .ok_or("Private kubeconfig contexts")?;
        if clusters.len() != 1
            || contexts.len() != 1
            || contexts[0]["name"] != self.context
            || contexts[0]["context"]["cluster"] != clusters[0]["name"]
        {
            return Err(
                "Private kubeconfig does not name exactly the owned context/cluster".into(),
            );
        }
        let cfg = &clusters[0]["cluster"];
        let server = cfg["server"].as_str().ok_or("API server")?;
        let ca = cfg["certificate-authority-data"]
            .as_str()
            .ok_or("Pinned API CA")?;
        if !server.starts_with("https://127.0.0.1:")
            || ca.is_empty()
            || cfg["insecure-skip-tls-verify"] == true
        {
            return Err("Private context must use its local TLS endpoint and CA".into());
        }
        use sha2::{Digest, Sha256};
        Ok(
            json!({"context":self.context,"server":server,"ca_sha256":format!("{:x}",Sha256::digest(ca.as_bytes()))}),
        )
    }
    pub fn kube(&self, args: &[&str], input: Option<&Path>, seconds: u64) -> Result<String> {
        let owner: Value = state::read_json(&self.results.join("native-owner.json"))?;
        self.bind(&owner)?;
        if state::hash_file(&self.kubeconfig())? != owner["kubeconfig_sha256"] {
            return Err("Private kubeconfig authentication data changed".into());
        }
        if self.config_profile()? != owner["api_profile"] {
            return Err("Context server/CA changed after bootstrap".into());
        }
        let system: Value = serde_json::from_str(&self.raw_kube(
            &["get", "namespace", "kube-system", "-o", "json"],
            None,
            30,
        )?)?;
        if system["metadata"]["uid"] != owner["kube_system_uid"] {
            return Err("Native Kubernetes cluster identity changed".into());
        }
        self.raw_kube(args, input, seconds)
    }
    pub fn apply(&self, value: &Value) -> Result<Value> {
        let path = self.document("apply", value)?;
        let text = self.kube(&["apply", "-f", "-", "-o", "json"], Some(&path), 60)?;
        Ok(serde_json::from_str(&text)?)
    }
    pub fn bind(&self, receipt: &Value) -> Result<()> {
        if receipt["root"] != self.root.to_str().ok_or("root")?
            || receipt["endpoint"] != self.endpoint
            || receipt["cluster"] != self.cluster
            || receipt["context"] != self.context
        {
            return Err("Receipt belongs to a different checkout/daemon/context".into());
        }
        Ok(())
    }
    pub fn nodes(&self) -> Result<BTreeMap<String, Value>> {
        let text = self.run(
            "docker",
            &[
                "container",
                "ls",
                "--all",
                "--no-trunc",
                "--format",
                "{{json .}}",
            ],
            None,
            30,
        )?;
        let mut nodes = BTreeMap::new();
        let expected = BTreeSet::from([
            format!("{}-control-plane", self.cluster),
            self.workers[0].clone(),
            self.workers[1].clone(),
            self.workers[2].clone(),
        ]);
        for line in text.lines() {
            let row: Value = serde_json::from_str(line)?;
            let name = row["Names"].as_str().ok_or("Native container name")?;
            let labels = row["Labels"].as_str().ok_or("Native container labels")?;
            let marked = labels
                .split(',')
                .any(|v| v == format!("io.x-k8s.kind.cluster={}", self.cluster));
            if marked || expected.contains(name) {
                let id = row["ID"].as_str().ok_or("Native node ID")?;
                if id.len() != 64
                    || !id.bytes().all(|b| b.is_ascii_hexdigit())
                    || !marked
                    || !expected.contains(name)
                    || nodes.contains_key(name)
                {
                    return Err("Unknown/replaced/ambiguous owned kind node".into());
                }
                let values = self.json("docker", &["inspect", id], 30)?;
                let v = &values[0];
                if values.as_array().is_none_or(|a| a.len() != 1)
                    || v["Id"] != id
                    || v["Config"]["Labels"]["io.x-k8s.kind.cluster"] != self.cluster
                {
                    return Err("Native node inspection mismatch".into());
                }
                nodes.insert(name.into(), node_identity(v));
            }
        }
        Ok(nodes)
    }
    pub fn owner(&self, missing: bool) -> Result<Value> {
        let owner: Value = state::read_json(&self.results.join("native-owner.json"))?;
        self.bind(&owner)?;
        let actual = self.nodes()?;
        verify_node_set(&actual, &owner["nodes"], missing)?;
        verify_volumes(self, &owner["volumes"], missing)?;
        Ok(owner)
    }
    pub fn ready(&self) -> Result<Value> {
        for name in [
            "native-bootstrap-intent.json",
            "native-teardown-intent.json",
            "native-destroy-intent.json",
            "native-verified-down",
        ] {
            state::real_tree(&self.results.join(name), true)?;
            if self.results.join(name).exists() {
                return Err("Finish pending lifecycle cleanup before new work".into());
            }
        }
        crate::tasks::no_pending(self)?;
        let owner = self.owner(false)?;
        if owner["inputs"] != source::inputs(&self.root)? {
            return Err("Deployment/workload source changed since native bootstrap".into());
        }
        crate::deployment::guard(self)?;
        Ok(owner)
    }
}
pub fn node_identity(v: &Value) -> Value {
    json!({"Id":v["Id"],"Name":v["Name"],"Image":v["Image"],"Labels":v["Config"]["Labels"],"Mounts":v["Mounts"],"Ports":v["NetworkSettings"]["Ports"]})
}
pub fn volume_identity(v: &Value) -> Value {
    json!({"Name":v["Name"],"Driver":v["Driver"],"CreatedAt":v["CreatedAt"],"Mountpoint":v["Mountpoint"],"Labels":v["Labels"],"Options":v["Options"]})
}
pub fn verify_volumes(lab: &Lab, expected: &Value, missing: bool) -> Result<()> {
    let present = lab.run(
        "docker",
        &["volume", "ls", "--format", "{{.Name}}"],
        None,
        30,
    )?;
    for (name, value) in expected.as_object().ok_or("Owned node volumes")? {
        if !present.lines().any(|s| s == name) {
            if missing {
                continue;
            } else {
                return Err("Required node volume absent".into());
            }
        }
        let v = lab.json("docker", &["volume", "inspect", name], 30)?;
        if v.as_array().is_none_or(|a| a.len() != 1) || volume_identity(&v[0]) != *value {
            return Err("Node volume was replaced; preserve foreign state".into());
        }
    }
    Ok(())
}
pub fn bootstrap(lab: &Lab) -> Result<()> {
    crate::teardown::prepare_next(lab)?;
    if lab.results.join("native-owner.json").exists() {
        let owner = lab.owner(false)?;
        if owner["inputs"] != source::inputs(&lab.root)? {
            return Err("Bootstrap source inputs changed".into());
        }
        if exists_native(&lab.results.join("native-bootstrap-intent.json")) {
            return Err(
                "Interrupted bootstrap requires exact identity inspection before reuse".into(),
            );
        }
        let _: Value = state::read_json(&lab.results.join("native-imports.json"))?;
        lab.kube(&["get", "namespace", "kube-system", "-o", "json"], None, 30)?;
        return Ok(());
    }
    fresh_state(lab)?;
    crate::tasks::no_pending(lab)?;
    if !lab.nodes()?.is_empty() {
        return Err("Unreceipted kind nodes exist".into());
    }
    tools::prepare(lab)?;
    tools::disk_reserve(lab, 20 * 1024u64.pow(3))?;
    let image = tools::build(lab)?;
    let generation = state::unique_name()?;
    let intent = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":generation,"inputs":source::inputs(&lab.root)?,"image":image});
    state::write_json_once(&lab.results.join("native-bootstrap-intent.json"), &intent)?;
    let journal = lab.results.join("native-state");
    state::real_tree(&journal, true)?;
    fs::create_dir(&journal)?;
    let config = json!({"kind":"Cluster","apiVersion":"kind.x-k8s.io/v1alpha4","nodes":[{"role":"control-plane"},{"role":"worker","extraMounts":[{"hostPath":journal,"containerPath":"/journal"}]},{"role":"worker","extraMounts":[{"hostPath":journal,"containerPath":"/journal"}]},{"role":"worker","extraMounts":[{"hostPath":journal,"containerPath":"/journal"}]}]});
    let path = lab.document("kind-config", &config)?;
    lab.run("docker", &["pull", NODE], None, 900)?;
    let cfg = lab.kubeconfig();
    lab.run(
        "kind",
        &[
            "create",
            "cluster",
            "--name",
            &lab.cluster,
            "--image",
            NODE,
            "--kubeconfig",
            cfg.to_str().ok_or("kubeconfig")?,
            "--config",
            path.to_str().ok_or("kind config")?,
            "--wait",
            "180s",
        ],
        None,
        300,
    )?;
    let nodes = lab.nodes()?;
    if nodes.len() != 4 {
        return Err("Expected exactly four owned kind nodes".into());
    }
    let profile = lab.config_profile()?;
    let cp = &nodes[&format!("{}-control-plane", lab.cluster)];
    let port = cp["Ports"]["6443/tcp"][0]["HostPort"]
        .as_str()
        .ok_or("Owned control-plane API binding")?;
    if profile["server"] != format!("https://127.0.0.1:{port}") {
        return Err("Kubeconfig API is not the owned control plane".into());
    }
    let system: Value = serde_json::from_str(&lab.raw_kube(
        &["get", "namespace", "kube-system", "-o", "json"],
        None,
        30,
    )?)?;
    let mut volumes = serde_json::Map::new();
    for node in nodes.values() {
        for mount in node["Mounts"].as_array().ok_or("Node mounts")? {
            if mount["Type"] == "volume" {
                let name = mount["Name"].as_str().ok_or("Node volume")?;
                let v = lab.json("docker", &["volume", "inspect", name], 30)?;
                volumes.insert(name.into(), volume_identity(&v[0]));
            }
        }
    }
    let owner = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":generation,"inputs":intent["inputs"],"image":image,"nodes":nodes,"volumes":volumes,"api_profile":profile,"kube_system_uid":system["metadata"]["uid"],"kubeconfig_sha256":state::hash_file(&lab.kubeconfig())?,"controller_source":source::controller_source(&lab.root)?});
    state::write_json_once(&lab.results.join("native-owner.json"), &owner)?;
    finish_bootstrap(lab)
}

fn exists_native(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn build_preflight(lab: &Lab) -> Result<()> {
    fresh_state(lab)?;
    crate::tasks::no_pending(lab)?;
    if !lab.nodes()?.is_empty() {
        return Err("Unreceipted native nodes block build".into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fixture(root: PathBuf) -> Result<Lab> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(root.join("results"))?;
    let script = root.join("native-tool");
    fs::write(
        &script,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> calls
case "$1 $2" in
 'container ls') case "$*" in *'--filter volume='*) cat holders;; *) cat nodes;; esac;;
 'volume ls') cat volumes;;
 'volume inspect') cat "volume-$3.json";;
 'image inspect') cat image-inspection;;
 'inspect '*) cat "node-$2.json";;
 'logs '*) cat helper-logs;;
 'container rm') printf '%s\n' "$3" >> removed-nodes; : > nodes; if [ -f fail-node-removal ]; then rm fail-node-removal; exit 7; fi;;
 'volume rm') printf '%s\n' "$3" >> removed-volumes; : > volumes;;
 *)
  case " $* " in
   *' config view '*) cat profile;;
   *' get namespace kube-system '*) cat system;;
   *' get namespace pinot-lab '*) cat namespace;;
   *' get pods,replicasets,jobs,statefulsets '*) cat pod-graph;;
   *' get statefulsets,deployments,services,configmaps,secrets,persistentvolumeclaims,serviceaccounts,roles,rolebindings,poddisruptionbudgets '*) cat objects;;
   *' delete --raw /api/v1/namespaces/pinot-lab '*) cat > delete-options; : > namespace;;
   *' wait --for=delete namespace/pinot-lab '*) :;;
   *) echo "Unsupported fake operation $*" >&2; exit 9;;
  esac;;
esac
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    for name in ["nodes", "volumes", "namespace", "holders"] {
        fs::write(root.join(name), b"")?;
    }
    fs::write(root.join("objects"), b"{\"items\":[]}")?;
    fs::write(root.join("pod-graph"), b"{\"items\":[]}")?;
    let cluster = crate::process::namespace(&root);
    Ok(Lab {
        results: root.join("results"),
        context: format!("kind-{cluster}"),
        workers: [
            format!("{cluster}-worker"),
            format!("{cluster}-worker2"),
            format!("{cluster}-worker3"),
        ],
        cluster,
        runner: Runner::new(root.clone())?,
        endpoint: "unix:///isolated-fake.sock".into(),
        programs: BTreeMap::from([
            ("docker".into(), script.clone()),
            ("kubectl".into(), script.clone()),
            ("kind".into(), script.clone()),
            ("helm".into(), script),
        ]),
        root,
        task_lock: Default::default(),
    })
}

fn fresh_state(lab: &Lab) -> Result<()> {
    for entry in fs::read_dir(&lab.results)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("UTF8 state name")?;
        // Preserved Python-era OCI investigation, not a native generation receipt.
        // This exact regular log stays at its historical path and is never adopted.
        if name == "native-import-recovery.log" {
            state::regular(&path)?;
            continue;
        }
        if name.starts_with("native-")
            && ![
                "native-workload-build.json",
                "native-local-tasks",
                "native-report.json",
                "native-retired",
            ]
            .contains(&name)
        {
            return Err("Orphan or active native generation blocks resource creation; inspect preserved receipts".into());
        }
    }
    Ok(())
}
#[cfg(test)]
mod bootstrap_controls {
    use super::*;
    #[test]
    fn known_historical_import_log_does_not_mask_orphan_native_state() -> Result<()> {
        let root = state::test_directory("historical-import-log")?;
        let lab = fixture(root)?;
        let log = lab.results.join("native-import-recovery.log");
        fs::write(&log, b"original Python-era OCI evidence\n")?;
        let hash = state::hash_file(&log)?;
        fresh_state(&lab)?;
        assert!(!lab.root.join("calls").exists());
        for name in ["native-unknown.json", "native-state", "native-other.log"] {
            fs::write(lab.results.join(name), b"orphan")?;
            assert!(fresh_state(&lab).is_err());
            state::remove(&lab.results.join(name))?;
        }
        assert_eq!(state::hash_file(&log)?, hash);
        state::remove(&log)?;
        fs::create_dir(&log)?;
        assert!(fresh_state(&lab).is_err());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn orphan_state_and_journals_refuse_before_native_creation() -> Result<()> {
        for name in [
            "native-state",
            "native-case-inventory.json",
            "native-header.json",
            "native-trial-100.json",
            "native-tasks",
            "native-namespace-intent.json",
        ] {
            let root = state::test_directory("bootstrap-orphan")?;
            let lab = fixture(root)?;
            fs::write(lab.results.join(name), b"preserve")?;
            assert!(bootstrap(&lab).is_err());
            assert!(!lab.root.join("calls").exists());
            assert_eq!(fs::read(lab.results.join(name))?, b"preserve");
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod helm_home_controls {
    use super::*;
    #[test]
    fn symlinked_helm_homes_refuse_before_spawning_native_tool() -> Result<()> {
        for suffix in ["cache", "config", "data"] {
            let root = state::test_directory("helm-home")?;
            let lab = fixture(root)?;
            let outside = lab.root.join("sentinel-directory");
            fs::create_dir(&outside)?;
            fs::write(outside.join("sentinel"), b"preserve")?;
            fs::create_dir_all(lab.root.join(".build/helm"))?;
            std::os::unix::fs::symlink(&outside, lab.root.join(".build/helm").join(suffix))?;
            assert!(lab.run("helm", &["version"], None, 5).is_err());
            assert!(!lab.root.join("calls").exists());
            assert_eq!(fs::read(outside.join("sentinel"))?, b"preserve");
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
}

/// Docker Mounts is an unordered inventory. Keep every field, reject duplicate
/// destinations/records, and compare normalized copies without rewriting receipts.
fn normalized_node(value: &Value) -> Result<Value> {
    if !value.is_object() {
        return Err("Native node identity must be an object".into());
    }
    let mut normalized = value.clone();
    let mounts = normalized["Mounts"]
        .as_array_mut()
        .ok_or("Native node Mounts inventory")?;
    let mut destinations = BTreeSet::new();
    let mut records = BTreeSet::new();
    for mount in mounts.iter() {
        if !mount.is_object() {
            return Err("Native mount must be an object".into());
        }
        let destination = mount["Destination"]
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or("Native mount destination")?;
        if !destinations.insert(destination.to_owned())
            || !records.insert(serde_json::to_string(mount)?)
        {
            return Err("Duplicate native mount inventory".into());
        }
    }
    mounts.sort_by_cached_key(Value::to_string);
    Ok(normalized)
}
pub fn same_node(actual: &Value, expected: &Value) -> Result<bool> {
    Ok(normalized_node(actual)? == normalized_node(expected)?)
}
pub fn verify_node_set(
    actual: &BTreeMap<String, Value>,
    expected: &Value,
    allow_missing: bool,
) -> Result<()> {
    let expected = expected.as_object().ok_or("Owned node inventory")?;
    if !allow_missing && actual.len() != expected.len() {
        return Err("Native node disappeared or inventory changed".into());
    }
    for (name, node) in actual {
        if !same_node(node, expected.get(name).ok_or("Unknown native node")?)? {
            return Err("Native node identity changed".into());
        }
    }
    Ok(())
}

/// Explicit completion of a receipted bootstrap. It never creates/adopts nodes,
/// namespaces or workload data, and keeps the original phase provenance intact.
pub fn finish_bootstrap(lab: &Lab) -> Result<()> {
    let intent: Value = state::read_json(&lab.results.join("native-bootstrap-intent.json"))?;
    lab.bind(&intent)?;
    let owner = lab.owner(false)?;
    let expected = BTreeSet::from([
        format!("{}-control-plane", lab.cluster),
        lab.workers[0].clone(),
        lab.workers[1].clone(),
        lab.workers[2].clone(),
    ]);
    if owner["nodes"]
        .as_object()
        .ok_or("Bootstrap nodes")?
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        != expected
    {
        return Err("Bootstrap requires the exact original four-node inventory".into());
    }
    bootstrap_prerequisites(lab, &intent, &owner)?;
    tools::import_all(lab)?;
    let proof = tools::verify_imports(lab)?;
    publish_bootstrap_completion(lab, &intent, &owner, &proof)
}
fn bootstrap_prerequisites(lab: &Lab, intent: &Value, owner: &Value) -> Result<()> {
    let built: Value = state::read_json(&lab.results.join("native-workload-build.json"))?;
    bootstrap_agreement(intent, owner, &source::inputs(&lab.root)?, &built)?;
    for name in [
        "native-teardown-intent.json",
        "native-destroy-intent.json",
        "native-namespace-intent.json",
        "native-namespace.json",
        "native-deployment.json",
        "native-case-inventory.json",
        "native-control-case",
        "native-verified-down",
    ] {
        if exists_native(&lab.results.join(name)) {
            return Err("Existing application or lifecycle state blocks bootstrap recovery".into());
        }
    }
    for entry in fs::read_dir(&lab.results)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("UTF8 result name")?;
        if [
            "native-trial-",
            "native-environment-",
            "native-resources-",
            "native-verified-",
            "native-fault-",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        {
            return Err("Existing workload evidence blocks bootstrap completion".into());
        }
    }
    tasks_empty_journal(lab)?;
    crate::tasks::no_pending(lab)?;
    let image = owner["image"]["tag"]
        .as_str()
        .ok_or("Bootstrap workload tag")?;
    let native = lab.json("docker", &["image", "inspect", image], 30)?;
    if native.as_array().is_none_or(|images| images.len() != 1)
        || native[0]["Id"] != owner["image"]["docker_image_id"]
    {
        return Err("Original immutable workload image/tag changed".into());
    }
    // kube() checks the unchanged private credential bytes, CA/server and system UID.
    lab.kube(&["get", "namespace", "kube-system", "-o", "json"], None, 30)?;
    let namespace = lab.kube(
        &[
            "get",
            "namespace",
            NAMESPACE,
            "--ignore-not-found",
            "-o",
            "json",
        ],
        None,
        30,
    )?;
    if !namespace.trim().is_empty() {
        return Err(
            "Existing example namespace will not be adopted during bootstrap completion".into(),
        );
    }
    Ok(())
}
fn publish_bootstrap_completion(
    lab: &Lab,
    intent: &Value,
    owner: &Value,
    proof: &Value,
) -> Result<()> {
    if lab.owner(false)? != *owner {
        return Err("Original owner receipt changed during image imports".into());
    }
    // Imports can be long-running. These are publication gates, not merely an
    // entry preflight: changed source or newly created state must keep the intent.
    bootstrap_prerequisites(lab, intent, owner)?;
    let path = lab.results.join("native-bootstrap-complete.json");
    if path.exists() {
        let previous: Value = state::read_json(&path)?;
        lab.bind(&previous)?;
        if previous["owner"] != *owner
            || previous["intent"] != *intent
            || previous["imports"] != *proof
            || previous["passed"] != true
        {
            return Err("Existing bootstrap completion proof differs".into());
        }
    } else {
        state::write_json_once(
            &path,
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"owner":owner,"intent":intent,"imports":proof,"passed":true,"completion_controller_source":source::controller_source(&lab.root)?,"scope":"Explicit completion of original receipted bootstrap; original phase provenance unchanged"}),
        )?;
    }
    state::remove(&lab.results.join("native-bootstrap-intent.json"))?;
    Ok(())
}
fn tasks_empty_journal(lab: &Lab) -> Result<()> {
    let journal = lab.results.join("native-state");
    state::real_tree(&journal, false)?;
    if fs::read_dir(&journal)?.next().is_some() {
        return Err("Bootstrap journal is not empty; never recreate/reseed source data".into());
    }
    Ok(())
}

fn bootstrap_agreement(intent: &Value, owner: &Value, inputs: &Value, built: &Value) -> Result<()> {
    if owner["generation"].as_str().is_none_or(str::is_empty)
        || intent["generation"] != owner["generation"]
        || intent["inputs"] != owner["inputs"]
        || intent["image"] != owner["image"]
        || owner["inputs"] != *inputs
        || *built != owner["image"]
    {
        return Err(
            "Bootstrap source/image/generation agreement failed; preserve original receipts".into(),
        );
    }
    Ok(())
}
#[cfg(test)]
mod bootstrap_recovery_controls {
    use super::*;
    fn node() -> Value {
        json!({"Id":"original","Name":"/worker","Image":"sha256:original","Labels":{"io.x-k8s.kind.cluster":"owned"},"Mounts":[{"Type":"bind","Source":"/owned/journal","Destination":"/journal","RW":true},{"Type":"volume","Name":"original-volume","Source":"/var/lib/docker/volumes/original/_data","Destination":"/var","RW":true}],"Ports":{}})
    }
    #[test]
    fn mount_order_is_not_identity_but_every_field_and_duplicate_is_checked() -> Result<()> {
        let original = node();
        let mut current = original.clone();
        current["Mounts"].as_array_mut().ok_or("mounts")?.reverse();
        assert!(same_node(&current, &original)?);
        assert!(same_node(&json!("invalid"), &original).is_err());
        assert_eq!(original, node());
        for field in ["Source", "RW", "Destination"] {
            let mut changed = current.clone();
            changed["Mounts"][0][field] = json!("different");
            assert!(!same_node(&changed, &original)?);
        }
        for duplicate in [true, false] {
            let mut changed = original.clone();
            let mut mount = changed["Mounts"][0].clone();
            if !duplicate {
                mount["Source"] = "other-source".into();
            }
            changed["Mounts"]
                .as_array_mut()
                .ok_or("mounts")?
                .push(mount);
            assert!(same_node(&changed, &original).is_err());
        }
        let map = BTreeMap::from([("worker".into(), current)]);
        verify_node_set(&map, &json!({"worker":original}), false)?;
        verify_node_set(&BTreeMap::new(), &json!({"worker":node()}), true)?;
        assert!(verify_node_set(&BTreeMap::new(), &json!({"worker":node()}), false).is_err());
        Ok(())
    }
    #[test]
    fn bootstrap_completion_never_rebinds_source_image_or_generation() -> Result<()> {
        let inputs = json!({"workload":"original"});
        let built = json!({"docker_image_id":"sha256:original"});
        let owner = json!({"generation":"original","inputs":inputs,"image":built});
        let intent = owner.clone();
        bootstrap_agreement(&intent, &owner, &inputs, &built)?;
        for field in ["generation", "inputs", "image"] {
            let mut changed = intent.clone();
            changed[field] = json!("replacement");
            assert!(bootstrap_agreement(&changed, &owner, &inputs, &built).is_err());
        }
        assert!(bootstrap_agreement(&intent, &owner, &json!({"workload":"new"}), &built).is_err());
        assert!(
            bootstrap_agreement(&intent, &owner, &inputs, &json!({"docker_image_id":"new"}))
                .is_err()
        );
        assert_eq!(owner, intent);
        Ok(())
    }
    #[test]
    fn bootstrap_journal_must_be_empty_before_recovery() -> Result<()> {
        let root = state::test_directory("bootstrap-data")?;
        let lab = fixture(root)?;
        fs::create_dir(lab.results.join("native-state"))?;
        tasks_empty_journal(&lab)?;
        fs::create_dir(lab.results.join("native-state/cases"))?;
        assert!(tasks_empty_journal(&lab).is_err());
        assert!(!lab.root.join("calls").exists());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}

#[cfg(test)]
mod bootstrap_publication_controls {
    use super::*;
    fn fixture_with_source() -> Result<(Lab, Value, Value, PathBuf)> {
        let container = state::test_directory("bootstrap-publication")?;
        let root = container.join("kubernetes-helm");
        fs::create_dir(&root)?;
        let lab = fixture(root)?;
        let workload = container.join("delivery-status/delivery-workload");
        fs::create_dir_all(&workload)?;
        fs::write(workload.join("main.go"), b"original workload")?;
        std::os::unix::fs::symlink(
            "../delivery-status/delivery-workload",
            lab.root.join("delivery-workload"),
        )?;
        for name in [
            "deploy/schema.json",
            "deploy/table.json",
            "deploy/values.json",
            "config/backend-contract.json",
            "config/images.json",
        ] {
            let path = lab.root.join(name);
            fs::create_dir_all(path.parent().ok_or("input parent")?)?;
            fs::write(path, b"{}")?;
        }
        fs::create_dir(lab.results.join("native-state"))?;
        fs::write(lab.kubeconfig(), b"owned config")?;
        fs::write(
            lab.root.join("profile"),
            serde_json::to_vec(
                &json!({"clusters":[{"name":lab.cluster,"cluster":{"server":"https://127.0.0.1:12345","certificate-authority-data":"original-ca"}}],"contexts":[{"name":lab.context,"context":{"cluster":lab.cluster}}]}),
            )?,
        )?;
        fs::write(
            lab.root.join("system"),
            b"{\"metadata\":{\"uid\":\"original-system\"}}",
        )?;
        let image =
            json!({"tag":"fixture:sealed","docker_image_id":format!("sha256:{}","a".repeat(64))});
        fs::write(
            lab.root.join("image-inspection"),
            serde_json::to_vec(&json!([{"Id":image["docker_image_id"]}]))?,
        )?;
        let owner = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":"original","inputs":source::inputs(&lab.root)?,"image":image,"nodes":{},"volumes":{},"api_profile":lab.config_profile()?,"kube_system_uid":"original-system","kubeconfig_sha256":state::hash_file(&lab.kubeconfig())?});
        let intent = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"inputs":owner["inputs"],"image":image});
        state::write_json_once(&lab.results.join("native-owner.json"), &owner)?;
        state::write_json_once(&lab.results.join("native-bootstrap-intent.json"), &intent)?;
        state::write_json_once(&lab.results.join("native-workload-build.json"), &image)?;
        Ok((lab, intent, owner, container))
    }
    #[test]
    fn state_drift_during_imports_blocks_completion_and_retains_original_intent() -> Result<()> {
        for change in [
            "workload",
            "configuration",
            "journal",
            "namespace",
            "build-receipt",
        ] {
            let (lab, intent, owner, container) = fixture_with_source()?;
            bootstrap_prerequisites(&lab, &intent, &owner)?; // Valid entry preflight before simulated long imports.
            let intent_sha = state::hash_file(&lab.results.join("native-bootstrap-intent.json"))?;
            match change {
                "workload" => fs::write(
                    container.join("delivery-status/delivery-workload/main.go"),
                    b"changed during imports",
                )?,
                "configuration" => fs::write(
                    lab.root.join("config/backend-contract.json"),
                    b"changed during imports",
                )?,
                "journal" => fs::write(
                    lab.results.join("native-state/unexpected-data"),
                    b"new source data",
                )?,
                "namespace" => fs::write(
                    lab.root.join("namespace"),
                    b"{\"metadata\":{\"uid\":\"new-namespace\"}}",
                )?,
                _ => state::replace_file(&lab.results.join("native-workload-build.json"), b"{}")?,
            }
            assert!(
                publish_bootstrap_completion(&lab, &intent, &owner, &json!({})).is_err(),
                "{change}"
            );
            assert_eq!(
                state::hash_file(&lab.results.join("native-bootstrap-intent.json"))?,
                intent_sha
            );
            assert!(!lab.results.join("native-bootstrap-complete.json").exists());
            fs::remove_dir_all(container)?;
        }
        Ok(())
    }
}
