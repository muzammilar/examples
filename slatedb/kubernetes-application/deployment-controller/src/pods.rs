use crate::{evidence::*, process::Native};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
pub const CLUSTER: &str = "slatedb-application";
pub const CONTEXT: &str = "kind-slatedb-application";
pub const WORKER: &str = "slatedb-application-worker";
pub const SECOND: &str = "slatedb-application-worker2";
pub const IMAGE: &str = "slatedb-kubernetes-workload:local";
pub const NODE: &str =
    "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5";
#[derive(Clone)]
pub struct Lab {
    pub root: PathBuf,
    pub results: PathBuf,
    pub native: Native,
    pub endpoint: String,
}
impl Lab {
    pub fn new(root: PathBuf) -> Result<Self> {
        let root = root.canonicalize()?;
        let results = root.join("results");
        directory(&results)?;
        let native = Native::new(root.clone())?;
        Ok(Self {
            root,
            results,
            native,
            endpoint: String::new(),
        })
    }
    pub fn connect(&mut self) -> Result<()> {
        let endpoint = if let Ok(value) = std::env::var("DOCKER_HOST") {
            value
        } else {
            self.native.run(
                &[
                    "docker",
                    "context",
                    "inspect",
                    "--format",
                    "{{(index .Endpoints \"docker\").Host}}",
                ],
                "",
                15,
            )?
        };
        ensure!(
            endpoint.starts_with("unix:///") && !endpoint.contains(['\r', '\n', '\0']),
            "Only explicit local Unix Docker endpoints are permitted"
        );
        self.endpoint = endpoint.clone();
        self.native.env.insert("DOCKER_HOST".into(), endpoint);
        self.native.env.insert(
            "KUBECONFIG".into(),
            self.kubeconfig().to_string_lossy().into_owned(),
        );
        self.native
            .env
            .insert("KIND_EXPERIMENTAL_PROVIDER".into(), "docker".into());
        Ok(())
    }
    pub fn kubeconfig(&self) -> PathBuf {
        self.results.join("kubeconfig")
    }
    pub fn save(&self, name: &str, value: &Value) -> Result<()> {
        save(&self.results.join(name), value)
    }
    pub fn run(&self, args: &[&str]) -> Result<String> {
        ensure!(
            !self.endpoint.is_empty(),
            "Offline lab cannot execute native tools"
        );
        self.native.run(args, "", 300)
    }
    pub fn kube(&self, args: &[&str], input: &str) -> Result<String> {
        self.guard_kubeconfig()?;
        let tool = self.root.join(".build/bin/kubectl");
        let config = self.kubeconfig();
        let mut command = vec![
            tool.to_str().context("kubectl path")?,
            "--kubeconfig",
            config.to_str().context("kubeconfig path")?,
            "--context",
            CONTEXT,
            "-n",
            "slatedb-lab",
        ];
        command.extend_from_slice(args);
        ensure!(
            !self.endpoint.is_empty(),
            "Offline lab cannot execute native tools"
        );
        self.native.run(&command, input, 240)
    }
    pub fn document(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.kube(args, "")?)?)
    }
    pub fn apply(&self, value: &Value) -> Result<()> {
        self.kube(&["apply", "-f", "-"], &value.to_string())?;
        Ok(())
    }
    pub fn nodes(&self) -> Result<Value> {
        let mut values = serde_json::Map::new();
        for name in self
            .run(&["kind", "get", "nodes", "--name", CLUSTER])?
            .lines()
        {
            let info: Value = serde_json::from_str(&self.run(&["docker", "inspect", name])?)?;
            values.insert(name.to_owned(), info[0]["Id"].clone());
        }
        Ok(Value::Object(values))
    }
    pub fn owner(&self) -> Result<()> {
        ensure!(
            self.nodes()? == load(&self.results.join("cluster-owner.json"))?,
            "Cluster differs from owned native node receipt"
        );
        Ok(())
    }
    pub fn backend_image(&self) -> Result<String> {
        let digest = match self
            .run(&["docker", "version", "--format", "{{.Server.Arch}}"])?
            .as_str()
        {
            "arm64" => "1d857dc0ff7f0829e5f0228c7dd8d6907b4d1e7b01b553eb5c05c17c9a9a7b49",
            "amd64" => "340bc0cbb1eb0da6472bd45a7225dd9a48bae6d72771c98ead52200b5abd4352",
            _ => anyhow::bail!("Unsupported native Docker architecture"),
        };
        Ok(format!("chrislusf/seaweedfs:4.55@sha256:{digest}"))
    }
    pub fn import_image(&self, image: &str, nodes: &[&str]) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let base = if image == IMAGE {
            "docker.io/library/slatedb-kubernetes-workload"
        } else {
            ensure!(
                image.starts_with("chrislusf/seaweedfs:4.55@sha256:"),
                "Unexpected image import"
            );
            "docker.io/chrislusf/seaweedfs"
        };
        let arch = self.run(&["docker", "version", "--format", "{{.Server.Arch}}"])?;
        ensure!(
            ["arm64", "amd64"].contains(&arch.as_str()),
            "Unsupported Docker architecture"
        );
        let platform = format!("linux/{arch}");
        let archive = self
            .root
            .join(".build")
            .join(format!("image-{}.tar", unique()));
        let path = archive.to_str().context("Image archive")?;
        directory(&self.root.join(".build"))?;
        std::fs::OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(&archive)?;
        self.run(&[
            "docker",
            "save",
            "--platform",
            &platform,
            "--output",
            path,
            image,
        ])?;
        regular(&archive)?;
        let bytes = archive.metadata()?.len();
        ensure!(bytes > 0, "Exported image archive is empty");
        let digest = file_hash(&archive)?;
        let owner = load(&self.results.join("cluster-owner.json"))?;
        for node in nodes {
            ensure!(
                [WORKER, SECOND].contains(node),
                "Image import node is outside this example"
            );
            let observed: Value = serde_json::from_str(&self.run(&["docker", "inspect", node])?)?;
            let id = string(&observed[0], "Id")?;
            ensure!(
                owner[*node] == id,
                "Image import node differs from owned receipt"
            );
            let import = unique();
            let staging = format!("/var/lib/slatedb-application-import-{import}");
            let destination = format!("{staging}/archive.tar");
            let intent = self
                .results
                .join("image-imports")
                .join(format!("{import}-intent.json"));
            save(
                &intent,
                &json!({"node":node,"container_id":id,"image":image,"platform":platform,"repository":base,"host_archive":archive,"archive_bytes":bytes,"archive_sha256":digest,"staging":staging}),
            )?;
            let created=self.run(&["docker","exec",id,"sh","-ec","test -d /var; test ! -L /var; test -d /var/lib; test ! -L /var/lib; mkdir -m 700 -- \"$1\"","sh",&staging]);
            let staging_created = created.is_ok();
            let outcome = created.and_then(|_| -> Result<()> {
                self.run(&["docker", "cp", path, &format!("{id}:{destination}")])?;
                let copied = self.run(&[
                    "docker",
                    "exec",
                    id,
                    "sh",
                    "-ec",
                    "test -f \"$1\" && test ! -L \"$1\"; stat -c %s -- \"$1\"; sha256sum -- \"$1\"",
                    "sh",
                    &destination,
                ])?;
                let mut lines = copied.lines();
                let size = lines
                    .next()
                    .context("Missing transferred image size")?
                    .parse::<u64>()?;
                let sha = lines
                    .next()
                    .and_then(|line| line.split_whitespace().next())
                    .context("Missing transferred image checksum")?;
                ensure!(
                    size == bytes && sha == digest && lines.next().is_none(),
                    "Transferred image archive differs from host export"
                );
                self.run(&[
                    "docker",
                    "exec",
                    id,
                    "ctr",
                    "--namespace",
                    "k8s.io",
                    "images",
                    "import",
                    "--platform",
                    &platform,
                    "--digests",
                    "--base-name",
                    base,
                    &destination,
                ])?;
                Ok(())
            });
            // Remove only this exact regular archive and empty private directory.
            // Failed imports retain the host archive and durable native captures.
            let cleanup = if staging_created {
                self.run(&["docker","exec",id,"sh","-ec","test -d \"$1\" && test ! -L \"$1\"; if test -e \"$1/archive.tar\" || test -L \"$1/archive.tar\"; then test -f \"$1/archive.tar\" && test ! -L \"$1/archive.tar\"; rm -- \"$1/archive.tar\"; fi; rmdir -- \"$1\"","sh",&staging])
            } else {
                Err(anyhow::anyhow!(
                    "Staging creation failed or remained ambiguous; preserve its receipted path"
                ))
            };
            save(
                &self
                    .results
                    .join("image-imports")
                    .join(format!("{import}-outcome.json")),
                &json!({"passed":outcome.is_ok()&&cleanup.is_ok(),"import_error":outcome.as_ref().err().map(|e|format!("{e:#}")),"cleanup_error":cleanup.as_ref().err().map(|e|format!("{e:#}")),"host_archive_retained_on_failure":outcome.is_err()||cleanup.is_err()}),
            )?;
            outcome?;
            cleanup?;
        }
        regular(&archive)?;
        fs::remove_file(archive)?;
        Ok(())
    }
    pub fn pod(&self, name: &str, args: &[&str], node: &str) -> Result<()> {
        ensure!(
            [WORKER, SECOND].contains(&node),
            "Workload node is outside this lab"
        );
        self.create_workload_pod(json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":name,"namespace":"slatedb-lab","labels":{"app":"slatedb-workload"}},"spec":{"nodeSelector":{"kubernetes.io/hostname":node},"restartPolicy":"Never","terminationGracePeriodSeconds":20,"tolerations":[{"key":"node.kubernetes.io/not-ready","operator":"Exists","effect":"NoExecute","tolerationSeconds":600},{"key":"node.kubernetes.io/unreachable","operator":"Exists","effect":"NoExecute","tolerationSeconds":600}],"securityContext":{"runAsUser":unsafe{nix::libc::getuid()},"runAsGroup":0},"containers":[{"name":"workload","image":IMAGE,"imagePullPolicy":"Never","args":args,"resources":{"requests":{"cpu":"100m","memory":"256Mi"},"limits":{"cpu":"1","memory":"768Mi"}},"securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},"env":[{"name":"S3_ENDPOINT","value":"http://object-store:8333"},{"name":"AWS_EC2_METADATA_DISABLED","value":"true"},{"name":"AWS_CONFIG_FILE","value":"/dev/null"},{"name":"AWS_SHARED_CREDENTIALS_FILE","value":"/dev/null"}],"volumeMounts":[{"name":"journal","mountPath":"/journal"}]}],"volumes":[{"name":"journal","hostPath":{"path":"/journal","type":"Directory"}}]}}))
    }
    fn pod_task(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            !name.is_empty()
                && name.len() <= 63
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "Invalid workload Pod name"
        );
        Ok(self.results.join("pod-tasks").join(name))
    }
    fn create_workload_pod(&self, mut pod: Value) -> Result<()> {
        let name = string(&pod["metadata"], "name")?.to_owned();
        let task = self.pod_task(&name)?;
        directory(task.parent().context("Pod task parent")?)?;
        ensure!(
            !task.try_exists()?,
            "Pod task already exists; never replay an ambiguous creation"
        );
        let namespace = self.document(&["get", "namespace", "slatedb-lab", "-o", "json"])?;
        let namespace_uid = string(&namespace["metadata"], "uid")?;
        ensure!(!namespace_uid.is_empty(), "Missing namespace UID");
        pod["metadata"]["labels"]["controller-token"] = json!(unique());
        fs::create_dir(&task)?;
        sync(task.parent().unwrap())?;
        let request = json!({"pod":pod,"root":self.root,"endpoint":self.endpoint,"cluster_owner_sha256":file_hash(&self.results.join("cluster-owner.json"))?,"namespace_uid":namespace_uid});
        save(&task.join("request.json"), &request)?;
        let observed: Value = serde_json::from_str(&self.kube(
            &["create", "-f", "-", "-o", "json"],
            &request["pod"].to_string(),
        )?)?;
        let uid = string(&observed["metadata"], "uid")?;
        validate_pod_identity(&request["pod"], uid, &observed)?;
        save(
            &task.join("native.json"),
            &json!({"uid":uid,"request_sha256":file_hash(&task.join("request.json"))?}),
        )
    }
    pub fn owned_pod(&self, name: &str) -> Result<Value> {
        let task = self.pod_task(name)?;
        let request = load(&task.join("request.json"))?;
        let native = load(&task.join("native.json"))?;
        ensure!(
            request["root"] == self.root.to_string_lossy().as_ref()
                && request["endpoint"] == self.endpoint
                && request["cluster_owner_sha256"]
                    == file_hash(&self.results.join("cluster-owner.json"))?
                && native["request_sha256"] == file_hash(&task.join("request.json"))?,
            "Pod request root/endpoint/ownership changed"
        );
        ensure!(
            !task.join("deleted.json").try_exists()?,
            "Pod task already finalized"
        );
        let observed = self.document(&["get", "pod", name, "-o", "json"])?;
        validate_pod_identity(&request["pod"], string(&native, "uid")?, &observed)?;
        Ok(observed)
    }
    pub fn remove_pod(&self, name: &str) -> Result<()> {
        let observed = self.owned_pod(name)?;
        let uid = string(&observed["metadata"], "uid")?;
        let task = self.pod_task(name)?;
        let proof = json!({"uid":uid,"request_sha256":file_hash(&task.join("request.json"))?});
        save(&task.join("delete-intent.json"), &proof)?;
        self.kube(
            &[
                "delete",
                "--raw",
                &format!("/api/v1/namespaces/slatedb-lab/pods/{name}"),
                "-f",
                "-",
            ],
            &json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":uid}})
                .to_string(),
        )?;
        self.kube(
            &[
                "wait",
                "--for=delete",
                &format!("pod/{name}"),
                "--timeout=180s",
            ],
            "",
        )?;
        ensure!(
            self.kube(
                &["get", "pod", name, "--ignore-not-found", "-o", "json"],
                ""
            )?
            .trim()
            .is_empty(),
            "Pod name reappeared after UID-precondition deletion; preserve task receipt"
        );
        save(&task.join("deleted.json"), &proof)
    }
    pub fn finish(&self, name: &str) -> Result<String> {
        let began = Instant::now();
        loop {
            let state = self.owned_pod(name)?;
            let phase = state["status"]["phase"].as_str().unwrap_or("");
            if ["Succeeded", "Failed"].contains(&phase) {
                let logs = self.kube(&["logs", name], "")?;
                // Logs are name-addressed. Bracket them with the sealed UID/spec
                // so a replacement cannot supply an owned success capture.
                self.owned_pod(name)?;
                self.save(&format!("pod-{name}.json"), &state)?;
                seal(
                    &self.results.join(format!("pod-{name}.log")),
                    logs.as_bytes(),
                )?;
                ensure!(
                    phase == "Succeeded",
                    "Failed workload {name}; preserve Pod/history"
                );
                return Ok(logs.trim().to_owned());
            }
            ensure!(
                began.elapsed() < Duration::from_secs(240),
                "Pod {name} exceeded deadline; preserve ambiguous effects"
            );
            thread::sleep(Duration::from_millis(500));
        }
    }
    pub fn workload(&self, args: &[&str]) -> Result<String> {
        let name = format!("tool-{}", now());
        self.pod(&name, args, WORKER)?;
        let output = self.finish(&name)?;
        self.remove_pod(&name)?;
        Ok(output)
    }
    pub fn verify_all(&self) -> Result<()> {
        crate::scenarios::source_identity(self)?;
        let cases = require_cases(&self.results)?;
        for case in cases {
            println!("{}", self.workload(&["verify", &case])?);
        }
        Ok(())
    }
    pub fn wait_file(&self, path: &Path, actor: Option<&str>) -> Result<()> {
        let began = Instant::now();
        while !path.try_exists()? {
            if let Some(actor) = actor {
                let state = self.owned_pod(actor)?;
                ensure!(
                    ![json!("Failed"), json!("Succeeded")].contains(&state["status"]["phase"]),
                    "Actor {actor} exited before {}",
                    path.display()
                );
            }
            ensure!(
                began.elapsed() < Duration::from_secs(180),
                "Missing native witness {}; preserve lab",
                path.display()
            );
            thread::sleep(Duration::from_millis(200));
        }
        regular(path)?;
        Ok(())
    }
    pub fn actor_exit(&self, name: &str, case: &Path, role: &str) -> Result<()> {
        self.finish(name)?;
        let state = self.owned_pod(name)?;
        let end = &state["status"]["containerStatuses"][0]["state"]["terminated"];
        save(
            &case.join(format!("{role}-exit.json")),
            &json!({"ExitCode":end["exitCode"],"OOMKilled":end["reason"]=="OOMKilled","Running":false,"native_pod_uid":state["metadata"]["uid"]}),
        )?;
        self.remove_pod(name)?;
        Ok(())
    }
}

pub fn validate_pod_identity(expected: &Value, uid: &str, observed: &Value) -> Result<()> {
    ensure!(
        !uid.is_empty() && observed["metadata"]["uid"] == uid,
        "Workload Pod UID changed"
    );
    for field in ["name", "namespace"] {
        ensure!(
            observed["metadata"][field] == expected["metadata"][field],
            "Workload Pod identity changed: {field}"
        );
    }
    ensure!(
        expected["metadata"]["labels"]["controller-token"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "Missing Pod request token"
    );
    for label in ["app", "controller-token"] {
        ensure!(
            observed["metadata"]["labels"][label] == expected["metadata"]["labels"][label],
            "Workload Pod request token/label changed"
        );
    }
    for field in [
        "nodeSelector",
        "restartPolicy",
        "terminationGracePeriodSeconds",
        "securityContext",
        "tolerations",
    ] {
        ensure!(
            observed["spec"][field] == expected["spec"][field],
            "Workload Pod spec changed: {field}"
        );
    }
    if let Some(node) = observed["spec"]["nodeName"]
        .as_str()
        .filter(|n| !n.is_empty())
    {
        ensure!(
            Some(node) == expected["spec"]["nodeSelector"]["kubernetes.io/hostname"].as_str(),
            "Workload Pod assigned to another node"
        );
    }
    for field in ["initContainers", "ephemeralContainers"] {
        ensure!(
            observed["spec"][field].is_null()
                || observed["spec"][field]
                    .as_array()
                    .is_some_and(Vec::is_empty),
            "Unexpected Pod container: {field}"
        );
    }
    let containers = observed["spec"]["containers"]
        .as_array()
        .context("Workload containers")?;
    ensure!(containers.len() == 1, "Expected one workload container");
    for field in [
        "name",
        "image",
        "imagePullPolicy",
        "args",
        "command",
        "envFrom",
        "workingDir",
        "resources",
        "securityContext",
        "env",
    ] {
        ensure!(
            containers[0][field] == expected["spec"]["containers"][0][field],
            "Workload container spec changed: {field}"
        );
    }
    let volumes = observed["spec"]["volumes"]
        .as_array()
        .context("Pod volumes")?;
    let journal = volumes
        .iter()
        .filter(|v| v["name"] == "journal")
        .collect::<Vec<_>>();
    ensure!(
        journal.len() == 1 && *journal[0] == expected["spec"]["volumes"][0],
        "Workload journal volume changed"
    );
    for volume in volumes.iter().filter(|v| v["name"] != "journal") {
        ensure!(
            volume["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("kube-api-access-"))
                && volume["projected"].is_object(),
            "Unexpected workload volume"
        );
    }
    let mounts = containers[0]["volumeMounts"]
        .as_array()
        .context("Workload volume mounts")?;
    let journal = mounts
        .iter()
        .filter(|v| v["name"] == "journal")
        .collect::<Vec<_>>();
    ensure!(
        journal.len() == 1
            && journal[0]["mountPath"] == "/journal"
            && journal[0].get("subPath").is_none()
            && journal[0].get("subPathExpr").is_none()
            && journal[0]["readOnly"] != true,
        "Workload journal mount changed"
    );
    for mount in mounts.iter().filter(|v| v["name"] != "journal") {
        ensure!(
            mount["mountPath"] == "/var/run/secrets/kubernetes.io/serviceaccount"
                && mount["readOnly"] == true
                && volumes
                    .iter()
                    .any(|v| v["name"] == mount["name"] && v["projected"].is_object()),
            "Unexpected workload mount"
        );
    }
    if observed["status"]["phase"] == "Succeeded" {
        let statuses = observed["status"]["containerStatuses"]
            .as_array()
            .context("Completed workload status")?;
        ensure!(
            statuses.len() == 1
                && statuses[0]["name"] == "workload"
                && statuses[0]["state"]["terminated"]["exitCode"] == 0
                && statuses[0]["state"]["terminated"]["reason"] != "OOMKilled",
            "Workload success lacks a successful native container exit"
        );
    }
    Ok(())
}

pub fn require_finished_pods(results: &Path) -> Result<()> {
    for task in entries(&results.join("pod-tasks"))? {
        directory_existing(&task)?;
        let request = load(&task.join("request.json"))
            .context("Unresolved Pod request; inspect before manual reconciliation")?;
        let native = load(&task.join("native.json"))
            .context("Unresolved Pod creation; never adopt by name")?;
        let deleted = load(&task.join("deleted.json")).context(
            "Unresolved Pod task; inspect UID and daemon-side effects before manual reconciliation",
        )?;
        let uid = string(&native, "uid")?;
        let proof = json!({"uid":uid,"request_sha256":file_hash(&task.join("request.json"))?});
        ensure!(
            !uid.is_empty()
                && native == proof
                && deleted == proof
                && load(&task.join("delete-intent.json"))? == proof
                && request["pod"]["metadata"]["uid"].is_null(),
            "Completed Pod task receipts disagree"
        );
    }
    Ok(())
}

impl Lab {
    pub fn record_kubeconfig(&self, nodes: &Value) -> Result<()> {
        regular(&self.kubeconfig())?;
        let tool = self.root.join(".build/bin/kubectl");
        let config: Value = serde_json::from_str(&self.native.run(
            &[
                tool.to_str().context("kubectl path")?,
                "--kubeconfig",
                self.kubeconfig().to_str().context("kubeconfig path")?,
                "--context",
                CONTEXT,
                "config",
                "view",
                "--raw",
                "--minify",
                "-o",
                "json",
            ],
            "",
            15,
        )?)?;
        ensure!(
            config["clusters"].as_array().is_some_and(|a| a.len() == 1)
                && config["users"].as_array().is_some_and(|a| a.len() == 1)
                && config["contexts"].as_array().is_some_and(|a| a.len() == 1),
            "Generated kubeconfig is ambiguous"
        );
        let user = &config["users"][0]["user"];
        ensure!(
            user.get("exec").is_none()
                && user.get("auth-provider").is_none()
                && user["client-certificate-data"].is_string()
                && user["client-key-data"].is_string(),
            "Generated kubeconfig must use embedded lab certificates; no credential plugins"
        );
        let control = format!("{CLUSTER}-control-plane");
        let info: Value = serde_json::from_str(&self.run(&["docker", "inspect", &control])?)?;
        ensure!(
            info[0]["Id"] == nodes[&control],
            "Control-plane identity differs"
        );
        let port = &info[0]["NetworkSettings"]["Ports"]["6443/tcp"][0];
        ensure!(port["HostIp"] == "127.0.0.1", "API must bind loopback");
        let expected = format!("https://127.0.0.1:{}", string(port, "HostPort")?);
        ensure!(
            config["clusters"][0]["cluster"]["server"] == expected
                && config["contexts"][0]["name"] == CONTEXT,
            "Kubeconfig targets another API/context"
        );
        let ca = string(
            &config["clusters"][0]["cluster"],
            "certificate-authority-data",
        )?;
        self.save("kubeconfig-identity.json",&json!({"version":1,"root":self.root,"endpoint":self.endpoint,"sha256":file_hash(&self.kubeconfig())?,"server":expected,"ca_sha256":hash(ca),"control_plane_id":nodes[&control]}))
    }
    pub fn guard_kubeconfig(&self) -> Result<()> {
        regular(&self.kubeconfig())?;
        let receipt = load(&self.results.join("kubeconfig-identity.json"))?;
        ensure!(
            receipt["version"] == 1
                && receipt["root"] == self.root.to_string_lossy().as_ref()
                && receipt["endpoint"] == self.endpoint
                && receipt["sha256"] == file_hash(&self.kubeconfig())?,
            "Private kubeconfig differs from its owned cluster receipt"
        );
        Ok(())
    }
}
