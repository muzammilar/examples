use crate::{evidence::*, pods::*};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn require_active(results: &Path, action: &str) -> Result<()> {
    if !["status", "report", "replay"].contains(&action) {
        require_finished_pods(results)?;
    }
    if ["down", "kind-down", "status", "report", "replay"].contains(&action) {
        return Ok(());
    }
    for name in [
        "teardown-intent.json",
        "destroy-intent.json",
        "verified-down",
        "bootstrap-intent.json",
    ] {
        ensure!(
            !results.join(name).exists(),
            "Finish pending down/kind-down before workload state changes"
        );
    }
    Ok(())
}
fn namespace(lab: &Lab) -> Result<Option<String>> {
    let output = lab.kube(
        &[
            "get",
            "namespace",
            "slatedb-lab",
            "--ignore-not-found=true",
            "-o",
            "json",
        ],
        "",
    )?;
    if output.is_empty() {
        Ok(None)
    } else {
        Ok(Some(
            string(&serde_json::from_str::<Value>(&output)?["metadata"], "uid")?.to_owned(),
        ))
    }
}
fn validate(lab: &Lab, intent: &Value) -> Result<()> {
    ensure!(
        intent["endpoint"] == lab.endpoint && intent["root"] == lab.root.to_string_lossy().as_ref(),
        "Teardown root/daemon endpoint differs"
    );
    ensure!(
        intent["version"] == 1
            && intent["cluster"] == CLUSTER
            && intent["context"] == CONTEXT
            && intent["kubeconfig"] == lab.kubeconfig().to_string_lossy().as_ref(),
        "Teardown receipt belongs elsewhere"
    );
    Ok(())
}
pub fn down(lab: &Lab) -> Result<()> {
    require_finished_pods(&lab.results)?;
    lab.owner()?;
    let path = lab.results.join("teardown-intent.json");
    let intent = if path.exists() {
        let intent = load(&path)?;
        validate(lab, &intent)?;
        ensure!(
            load(&lab.results.join("cluster-owner.json"))? == intent["nodes"]
                && source_digest(&lab.results.join("cases"))? == string(&intent, "source_proof")?,
            "Source/ownership changed after final verification"
        );
        intent
    } else {
        let before = source_digest(&lab.results.join("cases"))?;
        lab.verify_all()?;
        ensure!(
            source_digest(&lab.results.join("cases"))? == before,
            "Source changed during verification"
        );
        let uid = namespace(lab)?.context("Namespace absent without verified teardown intent")?;
        let intent = json!({"version":1,"cluster":CLUSTER,"context":CONTEXT,"root":lab.root,"endpoint":lab.endpoint,"kubeconfig":lab.kubeconfig(),"nodes":load(&lab.results.join("cluster-owner.json"))?,"source_proof":before,"namespace_uid":uid});
        save(&path, &intent)?;
        intent
    };
    if let Some(uid) = namespace(lab)? {
        ensure!(
            intent["namespace_uid"] == uid,
            "Namespace was replaced after final verification"
        );
        lab.kube(
            &[
                "delete",
                "--raw",
                "/api/v1/namespaces/slatedb-lab",
                "-f",
                "-",
            ],
            &json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":uid}})
                .to_string(),
        )?;
        lab.kube(
            &[
                "wait",
                "--for=delete",
                "namespace/slatedb-lab",
                "--timeout=180s",
            ],
            "",
        )?;
    }
    ensure!(namespace(lab)?.is_none(), "Owned namespace remains");
    seal(
        &lab.results.join("verified-down"),
        string(&intent, "source_proof")?.as_bytes(),
    )
}
fn remaining_nodes(lab: &Lab, expected: &Value) -> Result<Value> {
    let names = lab.run(&[
        "docker",
        "ps",
        "--all",
        "--filter",
        &format!("label=io.x-k8s.kind.cluster={CLUSTER}"),
        "--format",
        "{{.Names}}",
    ])?;
    let labels = names.lines().collect::<std::collections::BTreeSet<_>>();
    let mut remaining = serde_json::Map::new();
    let expected = expected.as_object().context("Node receipt")?;
    ensure!(
        labels.iter().all(|name| expected.contains_key(*name)),
        "Unknown kind node; refusing deletion"
    );
    for (name, id) in expected {
        let actual = lab.run(&[
            "docker",
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("name=^/{name}$"),
            "--format",
            "{{.ID}}",
        ])?;
        if !actual.is_empty() {
            ensure!(
                id == &actual && labels.contains(name.as_str()),
                "Recorded node name reused or lost owned label"
            );
            remaining.insert(name.clone(), json!(actual));
        }
    }
    ensure!(
        remaining.len() == labels.len(),
        "Node inventory changed during inspection"
    );
    Ok(Value::Object(remaining))
}
fn volume_identity(lab: &Lab, name: &str) -> Result<Value> {
    let values: Value = serde_json::from_str(&lab.run(&["docker", "volume", "inspect", name])?)?;
    ensure!(
        values.as_array().is_some_and(|v| v.len() == 1) && values[0]["Name"] == name,
        "Unexpected volume identity"
    );
    let info = &values[0];
    ensure!(
        info["CreatedAt"].is_string() && info["Driver"].is_string(),
        "Volume lacks identity evidence"
    );
    let mut result = serde_json::Map::new();
    for key in ["Name", "CreatedAt", "Driver", "Scope", "Options", "Labels"] {
        result.insert(key.into(), info[key].clone());
    }
    Ok(Value::Object(result))
}
fn archive(lab: &Lab, intent: &Value) -> Result<PathBuf> {
    let name = string(intent, "archive")?;
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()),
        "Invalid archive name"
    );
    let archive = lab.results.join("retired").join(name);
    require_private_directory(&archive)?;
    ensure!(
        load(&archive.join("archive-owner.json"))? == *intent,
        "Archive ownership differs"
    );
    Ok(archive)
}
fn proof(lab: &Lab, intent: &Value, completed: bool) -> Result<String> {
    let retained = archive(lab, intent)?;
    if let Some(expected) = intent.get("pod_task_files").filter(|v| !v.is_null()) {
        let active = lab.results.join("pod-tasks");
        let archived = retained.join("pod-tasks");
        ensure!(
            active.exists() != archived.exists(),
            "Expected exactly one frozen Pod task history"
        );
        ensure!(
            tree(if active.exists() { &active } else { &archived })? == *expected,
            "Pod task evidence changed after teardown reservation"
        );
    }
    let reserved = match intent.get("archive_member_proofs") {
        Some(value) => Some(
            value
                .as_object()
                .context("Reserved archive member proofs")?,
        ),
        None => {
            ensure!(completed, "Incomplete legacy destroy intent lacks reserved metadata proofs; preserve it for explicit reconciliation");
            None
        }
    };
    let members = intent["archive_members"]
        .as_array()
        .context("Archive members")?;
    let names = members
        .iter()
        .map(|v| v.as_str().context("Archive member name"))
        .collect::<Result<std::collections::BTreeSet<_>>>()?;
    ensure!(
        names.len() == members.len()
            && [
                "cases",
                "cluster-owner.json",
                "control-case",
                "verified-down"
            ]
            .iter()
            .all(|n| names.contains(n)),
        "Duplicate or missing required archive members"
    );
    if let Some(reserved) = reserved {
        ensure!(
            reserved
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>()
                == names,
            "Reserved proofs do not match every declared archive member"
        );
    }
    for name in names {
        ensure!(
            Path::new(name).file_name().is_some_and(|n| n == name)
                && [
                    "cases",
                    "cluster-owner.json",
                    "control-case",
                    "verified-down",
                    "kubeconfig-identity.json",
                    "case-receipts",
                    "pod-tasks",
                    "teardown-intent.json"
                ]
                .contains(&name),
            "Invalid declared archive member"
        );
        let active = lab.results.join(name);
        let archived = retained.join(name);
        refuse_link(&active)?;
        refuse_link(&archived)?;
        let active_present = active.try_exists()?;
        let archived_present = archived.try_exists()?;
        ensure!(
            active_present != archived_present && (!completed || archived_present),
            "Archive member must exist in exactly one owned location: {name}"
        );
        let path = if active_present { &active } else { &archived };
        let actual = if ["cases", "case-receipts", "pod-tasks"].contains(&name) {
            json!({"tree_sha256":hash(serde_json::to_vec(&tree(path)?)?)})
        } else {
            json!({"sha256":file_hash(path)?})
        };
        if let Some(reserved) = reserved {
            ensure!(
                reserved.get(name) == Some(&actual),
                "Reserved archive member evidence changed: {name}"
            );
        }
    }
    let retired = retained.join("cases");
    let active = lab.results.join("cases");
    ensure!(
        active.exists() != retired.exists(),
        "Expected exactly one source corpus during archival"
    );
    source_digest(if active.exists() { &active } else { &retired })
}
fn existing_volumes(lab: &Lab) -> Result<std::collections::BTreeSet<String>> {
    Ok(lab
        .run(&["docker", "volume", "ls", "--format", "{{.Name}}"])?
        .lines()
        .map(str::to_owned)
        .collect())
}
pub fn destroy(lab: &Lab) -> Result<()> {
    require_finished_pods(&lab.results)?;
    refuse_link(&lab.kubeconfig())?;
    let path = lab.results.join("destroy-intent.json");
    let intent = if path.exists() {
        let intent = load(&path)?;
        validate(lab, &intent)?;
        ensure!(intent.get("archive_member_proofs").is_some_and(Value::is_object), "Incomplete legacy destroy intent lacks reserved metadata proofs; preserve it for explicit reconciliation");
        intent
    } else if !lab.results.join("cluster-owner.json").exists() {
        if lab.results.join("bootstrap-intent.json").exists() {
            bail!("Interrupted infrastructure creation; inspect bootstrap intent and recorded resources before manual recovery; never adopt unreceipted nodes")
        }
        let reports = entries(&lab.results)?
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("cleanup-")
            })
            .collect::<Vec<_>>();
        let report = load(
            reports
                .last()
                .context("No active or completed destroy receipt")?,
        )?;
        let intent = load(
            &lab.results
                .join("retired")
                .join(string(&report, "archive")?)
                .join("destroy-intent.json"),
        )?;
        validate(lab, &intent)?;
        ensure!(
            proof(lab, &intent, true)? == string(&intent, "source_proof")?
                && remaining_nodes(lab, &intent["nodes"])? == json!({}),
            "Completed cleanup has changed source or live nodes"
        );
        let existing = existing_volumes(lab)?;
        ensure!(
            intent["volumes"]
                .as_object()
                .context("Volumes")?
                .keys()
                .all(|n| !existing.contains(n))
                && !lab.kubeconfig().exists(),
            "Completed cleanup has retained resources"
        );
        return Ok(());
    } else {
        lab.owner()?;
        let source = source_digest(&lab.results.join("cases"))?;
        ensure!(
            text(&lab.results.join("verified-down"))? == source && namespace(lab)?.is_none(),
            "Run verified down before deleting kind"
        );
        let nodes = load(&lab.results.join("cluster-owner.json"))?;
        ensure!(
            remaining_nodes(lab, &nodes)? == nodes,
            "Missing nodes before destroy intent"
        );
        let mut volumes = serde_json::Map::new();
        for (node, id) in nodes.as_object().context("Nodes")? {
            let info: Value = serde_json::from_str(&lab.run(&["docker", "inspect", node])?)?;
            ensure!(
                info[0]["Id"] == *id,
                "Node identity changed during volume capture"
            );
            for mount in info[0]["Mounts"].as_array().context("Node mounts")? {
                if mount["Type"] == "volume" {
                    let name = string(mount, "Name")?;
                    volumes.insert(name.into(), volume_identity(lab, name)?);
                }
            }
        }
        ensure!(!volumes.is_empty(), "No owned kind volumes captured");
        let mut members = vec![
            json!("cases"),
            json!("cluster-owner.json"),
            json!("control-case"),
            json!("verified-down"),
        ];
        if lab.results.join("kubeconfig-identity.json").exists() {
            members.push(json!("kubeconfig-identity.json"));
        }
        if lab.results.join("case-receipts").exists() {
            members.push(json!("case-receipts"));
        }
        if lab.results.join("pod-tasks").exists() {
            require_finished_pods(&lab.results)?;
            members.push(json!("pod-tasks"));
        }
        if lab.results.join("teardown-intent.json").exists() {
            members.push(json!("teardown-intent.json"));
        }
        let mut archive_member_proofs = serde_json::Map::new();
        for member in &members {
            let name = member.as_str().context("Archive member name")?;
            let path = lab.results.join(name);
            let digest = if ["cases", "case-receipts", "pod-tasks"].contains(&name) {
                json!({"tree_sha256":hash(serde_json::to_vec(&tree(&path)?)?)})
            } else {
                json!({"sha256":file_hash(&path)?})
            };
            archive_member_proofs.insert(name.to_owned(), digest);
        }
        let intent = json!({"version":1,"cluster":CLUSTER,"context":CONTEXT,"root":lab.root,"endpoint":lab.endpoint,"kubeconfig":lab.kubeconfig(),"nodes":nodes,"volumes":volumes,"source_proof":source,"kubeconfig_sha256":file_hash(&lab.kubeconfig())?,"archive":now().to_string(),"archive_members":members,"archive_member_proofs":archive_member_proofs});
        // Reserve after the durable intent: a crash cannot strand an undiscoverable archive.
        ensure!(
            !lab.results
                .join("retired")
                .join(string(&intent, "archive")?)
                .try_exists()?,
            "Archive name already exists; preserve unrelated evidence"
        );
        save(&path, &intent)?;
        intent
    };
    cleanup_config_guard(lab, &intent)?;
    let archive_path = lab
        .results
        .join("retired")
        .join(string(&intent, "archive")?);
    if !archive_path.exists() {
        directory(archive_path.parent().unwrap())?;
        private_directory(&archive_path)?;
        save(&archive_path.join("archive-owner.json"), &intent)?;
        sync(archive_path.parent().unwrap())?;
    } else if !archive_path.join("archive-owner.json").exists() {
        require_private_directory(&archive_path)?;
        let mut expected = serde_json::to_vec_pretty(&intent)?;
        expected.push(b'\n');
        for leftover in entries(&archive_path)? {
            ensure!(
                valid_staging(&leftover, &expected)?,
                "Archive contains unrelated evidence"
            );
        }
        save(&archive_path.join("archive-owner.json"), &intent)?;
    }
    ensure!(
        proof(lab, &intent, false)? == string(&intent, "source_proof")?,
        "Source changed after teardown"
    );
    if remaining_nodes(lab, &intent["nodes"])? != json!({}) {
        // kind edits its kubeconfig while deleting a cluster. Give it a private,
        // disposable file so an active-config replacement cannot redirect writes.
        let build = lab.root.join(".build");
        directory(&build)?;
        let temporary = build.join(format!("kind-cleanup-{}", unique()));
        private_directory(&temporary)?;
        let config = temporary.join("kubeconfig");
        seal(&config,b"apiVersion: v1\nkind: Config\nclusters: []\ncontexts: []\nusers: []\ncurrent-context: \"\"\n")?;
        let mut native = lab.native.clone();
        native
            .env
            .insert("KUBECONFIG".into(), config.to_string_lossy().into_owned());
        native.run(
            &[
                "kind",
                "delete",
                "cluster",
                "--name",
                CLUSTER,
                "--kubeconfig",
                config.to_str().context("Disposable kubeconfig")?,
            ],
            "",
            300,
        )?;
    }
    ensure!(
        remaining_nodes(lab, &intent["nodes"])? == json!({}),
        "Owned nodes remain"
    );
    let existing = existing_volumes(lab)?;
    for (name, identity) in intent["volumes"].as_object().context("Volumes")? {
        if existing.contains(name) {
            ensure!(
                volume_identity(lab, name)? == *identity,
                "Owned volume name reused"
            );
            lab.run(&["docker", "volume", "rm", name])?;
        }
    }
    let existing = existing_volumes(lab)?;
    ensure!(
        intent["volumes"]
            .as_object()
            .unwrap()
            .keys()
            .all(|n| !existing.contains(n)),
        "Owned volumes remain"
    );
    cleanup_config_guard(lab, &intent)?;
    if lab.kubeconfig().exists() {
        regular(&lab.kubeconfig())?;
        fs::remove_file(lab.kubeconfig())?;
        sync(&lab.results)?;
    }
    let archive_path = archive(lab, &intent)?;
    for member in intent["archive_members"]
        .as_array()
        .context("Archive members")?
    {
        let name = member.as_str().context("Archive member")?;
        ensure!(
            Path::new(name).file_name().is_some_and(|n| n == name),
            "Invalid archive member"
        );
        let source = lab.results.join(name);
        let target = archive_path.join(name);
        match (source.exists(), target.exists()) {
            (true, false) => {
                fs::rename(source, target)?;
                sync(&lab.results)?;
                sync(&archive_path)?
            }
            (false, true) => {}
            _ => bail!("Ambiguous interrupted archive member {name}"),
        }
    }
    ensure!(
        proof(lab, &intent, false)? == string(&intent, "source_proof")?,
        "Source changed during archival"
    );
    let removed = intent["volumes"]
        .as_object()
        .unwrap()
        .keys()
        .collect::<Vec<_>>();
    lab.save(&format!("cleanup-{}.json",string(&intent,"archive")?),&json!({"passed":true,"cluster":CLUSTER,"archive":intent["archive"],"source_proof":intent["source_proof"],"node_volumes_removed":removed,"private_kubeconfig_removed":true}))?;
    let archived = archive_path.join("destroy-intent.json");
    ensure!(!archived.exists(), "Destroy intent exists twice");
    fs::rename(path, archived)?;
    sync(&lab.results)?;
    sync(&archive_path)
}
fn tools(lab: &Lab) -> Result<()> {
    let target = lab.root.join(".build/bin/kubectl");
    let receipt = target.with_extension("sha256");
    if target.exists() && receipt.exists() {
        let record = text(&receipt)?;
        if record.trim() == format!("v1.37.0 {}", file_hash(&target)?) {
            return Ok(());
        }
    }
    directory(target.parent().unwrap())?;
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        _ => bail!("Unsupported kubectl OS"),
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => bail!("Unsupported kubectl architecture"),
    };
    let url = format!("https://dl.k8s.io/release/v1.37.0/bin/{system}/{arch}/kubectl");
    let pending = target.with_extension(format!("pending-{}", unique()));
    lab.run(&[
        "curl",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        &url,
        "--output",
        pending.to_str().unwrap(),
    ])?;
    let expected = lab.run(&[
        "curl",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        &format!("{url}.sha256"),
    ])?;
    ensure!(
        file_hash(&pending)? == expected,
        "kubectl checksum mismatch"
    );
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o755))?;
    if target.exists() {
        regular(&target)?;
    }
    fs::rename(pending, &target)?;
    if receipt.exists() {
        regular(&receipt)?;
        fs::remove_file(&receipt)?;
    }
    seal(&receipt, format!("v1.37.0 {expected}\n").as_bytes())?;
    sync(target.parent().unwrap())
}
pub fn kind_up(lab: &Lab) -> Result<()> {
    ensure!(!lab.results.join("bootstrap-intent.json").exists(),"Interrupted kind creation: inspect bootstrap intent/native resources; never replay blindly");
    refuse_link(&lab.kubeconfig())?;
    if !lab.results.join("cluster-owner.json").exists() {
        ensure!(
            !lab.kubeconfig().try_exists()?,
            "Unowned private kubeconfig already exists; refuse overwrite"
        );
    } else {
        lab.guard_kubeconfig()?;
    }
    tools(lab)?;
    prepare(&lab.root)?;
    lab.run(&["docker", "build", "--tag", IMAGE, ".build/kv-workload"])?;
    let clusters = lab.run(&["kind", "get", "clusters"])?;
    if !clusters.lines().any(|c| c == CLUSTER) {
        ensure!(
            !lab.results.join("cluster-owner.json").exists(),
            "Missing receipted cluster; inspect before recreating"
        );
        let config = json!({"kind":"Cluster","apiVersion":"kind.x-k8s.io/v1alpha4","nodes":[{"role":"control-plane"},{"role":"worker","extraMounts":[{"hostPath":lab.results,"containerPath":"/journal"}]},{"role":"worker","extraMounts":[{"hostPath":lab.results,"containerPath":"/journal"}]}]});
        let config_path = lab
            .root
            .join(".build")
            .join(format!("kind-config-{}.json", unique()));
        save(&config_path, &config)?;
        let intent = json!({"version":1,"root":lab.root,"endpoint":lab.endpoint,"cluster":CLUSTER,"context":CONTEXT,"kubeconfig":lab.kubeconfig(),"config_sha256":file_hash(&config_path)?,"created_ns":now().to_string(),"expected_nodes":[format!("{CLUSTER}-control-plane"),WORKER,SECOND]});
        lab.save("bootstrap-intent.json", &intent)?;
        let result = lab.run(&[
            "kind",
            "create",
            "cluster",
            "--name",
            CLUSTER,
            "--image",
            NODE,
            "--kubeconfig",
            lab.kubeconfig().to_str().unwrap(),
            "--config",
            config_path.to_str().unwrap(),
            "--wait",
            "180s",
        ]);
        match result {
            Ok(_) => {
                let nodes = lab.nodes()?;
                lab.record_kubeconfig(&nodes)?;
                lab.save("cluster-owner.json", &nodes)?;
                lab.save(&format!("bootstrap-completed-{}.json", now()), &intent)?;
                fs::remove_file(lab.results.join("bootstrap-intent.json"))?;
                sync(&lab.results)?
            }
            Err(error) => {
                if let Ok(nodes) = lab.nodes() {
                    lab.save(&format!("bootstrap-observed-{}.json",now()),&json!({"intent":intent,"native_nodes":nodes,"state":"ambiguous; not adopted"}))?;
                }
                return Err(error);
            }
        }
    }
    lab.owner()?;
    let backend = lab.backend_image()?;
    lab.run(&["docker", "pull", &backend])?;
    lab.import_image(&backend, &[WORKER])?;
    lab.import_image(IMAGE, &[WORKER, SECOND])
}
pub fn up(lab: &Lab) -> Result<()> {
    lab.owner()?;
    lab.apply(&json!({"apiVersion":"v1","kind":"Namespace","metadata":{"name":"slatedb-lab"}}))?;
    lab.apply(&json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"object-config","namespace":"slatedb-lab"},"data":{"s3.json":text(&lab.root.join("deploy/s3.json"))?,"filer.toml":text(&lab.root.join("deploy/filer.toml"))?}}))?;
    let mut backend = load(&lab.root.join("deploy/backend.json"))?;
    backend["items"][1]["spec"]["template"]["spec"]["containers"][0]["image"] =
        json!(lab.backend_image()?);
    lab.apply(&backend)?;
    lab.kube(
        &[
            "rollout",
            "status",
            "statefulset/object-store",
            "--timeout=240s",
        ],
        "",
    )?;
    crate::scenarios::source_identity(lab)?;
    let shell = |input: &str| {
        lab.kube(
            &[
                "exec",
                "-i",
                "object-store-0",
                "--",
                "weed",
                "shell",
                "-master=object-store:9333",
                "-filer=object-store:8888",
            ],
            input,
        )
    };
    let inventory = shell("s3.bucket.list\n")?;
    shell("fs.configure -locationPrefix=/buckets/slatedb-lab -replication=000 -fsync=true -volumeGrowthCount=1 -apply\n")?;
    if !inventory
        .lines()
        .any(|line| line.split_whitespace().next() == Some("slatedb-lab"))
    {
        shell("s3.bucket.create -name=slatedb-lab -owner=slatedb-lab\n")?;
    }
    if lab.results.join("control-case").exists() {
        lab.verify_all()
    } else {
        let prerequisite = lab.workload(&["init", "1", "1024", "1"])?;
        receipt_case(&lab.results, &prerequisite, "storage-prerequisite")?;
        println!("{}", lab.workload(&["contract", &prerequisite])?);
        let name = lab.workload(&["init", "10000", "1024", "128"])?;
        receipt_case(&lab.results, &name, "control")?;
        lab.workload(&["writer", &name, "a"])?;
        seal(&lab.results.join("control-case"), name.as_bytes())?;
        lab.verify_all()
    }
}

fn cleanup_config_guard(lab: &Lab, intent: &Value) -> Result<()> {
    refuse_link(&lab.kubeconfig())?;
    if lab.kubeconfig().try_exists()? {
        regular(&lab.kubeconfig())?;
        if let Some(expected) = intent.get("kubeconfig_sha256") {
            ensure!(
                expected.as_str() == Some(&file_hash(&lab.kubeconfig())?),
                "Private kubeconfig changed after destroy intent"
            );
        } else {
            lab.guard_kubeconfig()?;
        }
    }
    Ok(())
}
