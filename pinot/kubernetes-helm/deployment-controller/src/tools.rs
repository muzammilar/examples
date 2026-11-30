//! Pinned tools and OCI image imports; no inherited registry/cloud credentials.
use crate::{
    Result,
    cluster::{Lab, NODE},
    source, state,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
pub const CHART_URL: &str =
    "https://raw.githubusercontent.com/apache/pinot/release-1.6.0/helm/pinot-1.0.0.tgz";
pub const CHART_SHA: &str = "2d262e0d298cdc3969f2cb3aa82de1d932740b47f62e539922af98b76c717656";
fn download(lab: &Lab, url: &str, path: &Path) -> Result<()> {
    if !url.starts_with("https://dl.k8s.io/release/v1.37.0/") && url != CHART_URL {
        return Err("Unexpected tool/chart download endpoint".into());
    }
    state::real_tree(path, true)?;
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        "--max-time",
        "120",
        url,
        "--output",
        path.to_str().ok_or("download path")?,
    ]);
    crate::process::success(lab.runner.run(&mut command, 130)?, "download pinned tool")?;
    Ok(())
}
pub fn prepare(lab: &Lab) -> Result<()> {
    let dir = lab.root.join(".build/bin");
    state::real_tree(&dir, true)?;
    fs::create_dir_all(&dir)?;
    let binary = dir.join("kubectl");
    let receipt = dir.join("native-kubectl.json");
    if binary.exists() && receipt.exists() {
        let v: Value = state::read_json(&receipt)?;
        if v["version"] == "v1.37.0" && v["sha256"] == state::hash_file(&binary)? {
            return Ok(());
        }
        return Err("Existing kubectl differs from its owned pinned receipt".into());
    }
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        _ => return Err("Unsupported host OS".into()),
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return Err("Unsupported host architecture".into()),
    };
    let url = format!("https://dl.k8s.io/release/v1.37.0/bin/{system}/{arch}/kubectl");
    let pending = dir.join(format!(".kubectl-{}", state::unique_name()?));
    let sum = dir.join(format!(".kubectl-sha-{}", state::unique_name()?));
    download(lab, &url, &pending)?;
    download(lab, &format!("{url}.sha256"), &sum)?;
    let expected = fs::read_to_string(&sum)?;
    if state::hash_file(&pending)? != expected.trim() {
        return Err("Pinned kubectl checksum mismatch; downloads retained".into());
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o755))?;
    state::real_tree(&binary, true)?;
    fs::rename(pending, &binary)?;
    fs::File::open(&dir)?.sync_all()?;
    state::write_json_once(
        &receipt,
        &json!({"version":"v1.37.0","sha256":expected.trim(),"url":url}),
    )?;
    state::remove(&sum)?;
    Ok(())
}
pub fn chart(lab: &Lab) -> Result<PathBuf> {
    let path = lab.root.join(".build/pinot-1.0.0.tgz");
    if !path.exists() {
        download(lab, CHART_URL, &path)?;
    }
    if state::hash_file(&path)? != CHART_SHA {
        return Err("Pinned Helm chart digest mismatch".into());
    }
    Ok(path)
}
pub fn images(lab: &Lab) -> Result<BTreeMap<String, String>> {
    let arch = lab.run(
        "docker",
        &["version", "--format", "{{.Server.Arch}}"],
        None,
        15,
    )?;
    if !["arm64", "amd64"].contains(&arch.as_str()) {
        return Err("Unsupported Docker platform".into());
    }
    let pins: Value = state::read_json(&lab.root.join("config/images.json"))?;
    let mut map = BTreeMap::new();
    for (name, v) in pins.as_object().ok_or("Image pins")? {
        let repository = v["repository"].as_str().ok_or("Image repository")?;
        let digest = v["platforms"][&arch]
            .as_str()
            .ok_or("Pinned platform digest")?;
        if !digest.starts_with("sha256:") || digest.len() != 71 {
            return Err("Invalid platform image pin".into());
        }
        map.insert(name.clone(), format!("{repository}@{digest}"));
    }
    Ok(map)
}
pub fn build(lab: &Lab) -> Result<Value> {
    let manifest = source::materialize(&lab.root)?;
    use sha2::{Digest, Sha256};
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&manifest)?));
    let tag = format!(
        "docker.io/library/{}-workload:{}",
        lab.cluster,
        &fingerprint[..16]
    );
    lab.run(
        "docker",
        &["build", "--tag", &tag, ".build/delivery-workload"],
        None,
        1800,
    )?;
    let image = lab.json("docker", &["image", "inspect", &tag], 30)?;
    let id = image[0]["Id"].as_str().ok_or("Docker workload image ID")?;
    let observed = local_tool(lab, id, &["source"], None, 30)?;
    let mut expected = String::new();
    let context = lab.root.join(".build/delivery-workload");
    let mut paths = fs::read_dir(&context)?
        .map(|e| e.map(|v| v.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|p| p.extension().is_some_and(|s| s == "go"));
    paths.sort();
    paths.extend([context.join("go.mod"), context.join("go.sum")]);
    for p in paths {
        expected.push_str(&format!(
            "{}  {}\n",
            state::hash_file(&p)?,
            p.file_name()
                .ok_or("source filename")?
                .to_str()
                .ok_or("UTF8")?
        ));
    }
    if observed.trim() != expected.trim() {
        return Err("Workload embedded source differs from materialized checkout".into());
    }
    if source::tree(&context)? != manifest
        || source::tree(&source::workload(&lab.root)?)? != manifest
    {
        return Err(
            "Workload source/context changed during image build; do not attribute mixed inputs"
                .into(),
        );
    }
    let receipt = json!({"tag":tag,"docker_image_id":id,"source_manifest":manifest,"embedded_source":observed});
    state::replace_file(
        &lab.results.join("native-workload-build.json"),
        &serde_json::to_vec_pretty(&receipt)?,
    )?;
    Ok(receipt)
}
/// One-shot local inspection helpers have receipts too; no daemon mutation is
/// blindly retried after an interrupted create/start call.
pub fn local_tool(
    lab: &Lab,
    image: &str,
    args: &[&str],
    entrypoint: Option<&str>,
    seconds: u64,
) -> Result<String> {
    let resolved = lab.json("docker", &["image", "inspect", image], 30)?;
    if resolved.as_array().is_none_or(|images| images.len() != 1) {
        return Err("Expected one immutable helper image".into());
    }
    let image_id = resolved[0]["Id"]
        .as_str()
        .ok_or("Helper image identity")?
        .to_owned();
    if !image_id.starts_with("sha256:")
        || image_id.len() != 71
        || !image_id[7..].bytes().all(|v| v.is_ascii_hexdigit())
    {
        return Err("Invalid immutable helper image identity".into());
    }
    let dir = lab.results.join("native-local-tasks");
    state::real_tree(&dir, true)?;
    fs::create_dir_all(&dir)?;
    let name = format!("{}-inspection-{}", lab.cluster, state::unique_name()?);
    let path = dir.join(format!("{name}.json"));
    let mut receipt = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"name":name,"image":image_id,"args":args,"state":"creating"});
    state::write_json_once(&path, &receipt)?;
    let mut command = vec![
        "create",
        "--name",
        &name,
        "--network",
        "none",
        "--label",
        "examples.owner=pinot-kubernetes",
    ];
    if let Some(v) = entrypoint {
        command.extend(["--entrypoint", v]);
    }
    command.push(&image_id);
    command.extend(args);
    let id = lab.run("docker", &command, None, 30)?;
    if id.len() != 64 || !id.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err("Invalid native inspection task ID; preserve launch receipt".into());
    }
    receipt["id"] = id.clone().into();
    receipt["state"] = "created".into();
    state::replace_file(&path, &serde_json::to_vec_pretty(&receipt)?)?;
    let outcome = lab.output("docker", &["start", "--attach", &id], None, seconds, false)?;
    let state = lab.json("docker", &["inspect", &id], 30)?;
    state::write_json_once(&path.with_extension("inspect"), &state)?;
    state::write_once(&path.with_extension("stdout"), &outcome.stdout)?;
    state::write_once(&path.with_extension("stderr"), &outcome.stderr)?;
    if state[0]["Id"] != id
        || state[0]["Name"] != format!("/{name}")
        || state[0]["Image"] != image_id
        || state[0]["Config"]["Labels"]["examples.owner"] != "pinot-kubernetes"
        || state[0]["State"]["Running"] != false
    {
        return Err("Inspection task identity/running state differs; preserve it".into());
    }
    receipt["state"] = "removing".into();
    state::replace_file(&path, &serde_json::to_vec_pretty(&receipt)?)?;
    lab.run("docker", &["container", "rm", &id], None, 30)?;
    receipt["state"] = "complete".into();
    receipt["final_native_exit_code"] = state[0]["State"]["ExitCode"].clone();
    state::replace_file(&path, &serde_json::to_vec_pretty(&receipt)?)?;
    crate::process::success(outcome, "owned local inspection")
}
pub fn import_all(lab: &Lab) -> Result<()> {
    if lab.results.join("native-imports.json").exists() {
        verify_imports(lab)?;
        return Ok(());
    }

    let owner = lab.owner(false)?;
    let arch = lab.run(
        "docker",
        &["version", "--format", "{{.Server.Arch}}"],
        None,
        15,
    )?;
    let mut imports = serde_json::Map::new();
    for (name, image) in images(lab)?.into_iter().chain(std::iter::once((
        "workload".into(),
        owner["image"]["tag"].as_str().ok_or("Workload tag")?.into(),
    ))) {
        if name != "workload" {
            lab.run("docker", &["pull", &image], None, 900)?;
        }
        let original = lab.json("docker", &["image", "inspect", &image], 30)?;
        if original.as_array().is_none_or(|images| images.len() != 1) {
            return Err("Expected one pinned source image".into());
        }
        let id = original[0]["Id"]
            .as_str()
            .ok_or("Original Docker image ID")?
            .to_owned();
        let platform = lab.json(
            "docker",
            &[
                "image",
                "inspect",
                "--platform",
                &format!("linux/{arch}"),
                &id,
            ],
            30,
        )?;
        if platform.as_array().is_none_or(|images| images.len() != 1) {
            return Err("Expected one native platform inspection".into());
        }
        if name == "workload" && id != owner["image"]["docker_image_id"] {
            return Err("Workload tag changed before import".into());
        }
        let archive = lab
            .root
            .join(format!(".build/image-{}.tar", state::unique_name()?));
        state::real_tree(&archive, true)?;
        lab.run(
            "docker",
            &[
                "image",
                "save",
                "--platform",
                &format!("linux/{arch}"),
                "--output",
                archive.to_str().ok_or("archive")?,
                &image,
            ],
            None,
            300,
        )?;
        let selected = crate::oci_image::resolve(&archive, &original[0], &platform[0], &arch)?;
        let digest = &selected.manifest_digest;
        if name != "workload"
            && image.split_once('@').map(|(_, digest)| digest) != Some(digest.as_str())
        {
            return Err("Selected runnable manifest differs from configured platform pin".into());
        }
        let repository = image
            .split('@')
            .next()
            .ok_or("Image ref")?
            .rsplit_once(':')
            .filter(|(_, tag)| !tag.contains('/'))
            .map_or_else(
                || image.split('@').next().unwrap_or(&image),
                |(repo, _)| repo,
            );
        let reference = format!("{repository}@{digest}");
        let targets: Vec<_> = if name == "pinot" {
            lab.workers.iter().collect()
        } else {
            vec![&lab.workers[0]]
        };
        let mut alias_proofs = serde_json::Map::new();
        for node in targets {
            lab.owner(false)?;
            let node_id = owner["nodes"][node]["Id"]
                .as_str()
                .ok_or("Owned immutable image-import node")?;
            lab.run(
                "docker",
                &[
                    "exec",
                    "-i",
                    node_id,
                    "ctr",
                    "--namespace",
                    "k8s.io",
                    "images",
                    "import",
                    "--platform",
                    &format!("linux/{arch}"),
                    "--digests",
                    "--base-name",
                    repository,
                    "-",
                ],
                Some(&archive),
                300,
            )?;
            if name == "workload" {
                alias_proofs.insert(
                    node.clone(),
                    crate::image_alias::ensure(lab, &owner, node, &image, &reference, &selected)?,
                );
            }
            crate::image_alias::wait_cri(lab, node_id, &reference, &selected.image_config_digest)?;
        }
        imports.insert(name,json!({"reference":reference,"docker_image_id":id,"docker_inspect":original[0],"platform_docker_inspect":platform[0],"platform_request":{"image":id,"platform":format!("linux/{arch}")},"manifest_digest":digest,"image_config_digest":selected.image_config_digest,"oci_selection":selected,"workload_alias_proofs":alias_proofs,"archive_sha256":state::hash_file(&archive)?}));
        state::remove(&archive)?;
    }
    state::write_json_once(
        &lab.results.join("native-imports.json"),
        &Value::Object(imports),
    )
}
pub fn disk_reserve(lab: &Lab, required: u64) -> Result<()> {
    lab.run("docker", &["pull", NODE], None, 900)?;
    let text = local_tool(lab, NODE, &["-Pk", "/var"], Some("df"), 30)?;
    let free = text
        .lines()
        .nth(1)
        .and_then(|s| s.split_whitespace().nth(3))
        .ok_or("Native disk availability")?
        .parse::<u64>()?
        .checked_mul(1024)
        .ok_or("Disk size overflow")?;
    if free < required {
        return Err(format!(
            "Insufficient Docker disk reserve: {free} available, {required} required"
        )
        .into());
    }
    Ok(())
}

/// Reconcile an interrupted inspection helper only after its immutable container
/// is stopped. This never retries create/start or infers the caller's lost result.
pub fn finish_local_tasks(lab: &Lab) -> Result<()> {
    let directory = lab.results.join("native-local-tasks");
    if !directory.exists() {
        return Ok(());
    }
    state::real_tree(&directory, false)?;
    let mut errors = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && let Err(error) = finish_local_task(lab, &path)
        {
            errors.push(error.to_string());
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}
fn helper_identity(receipt: &Value, native: &Value) -> Result<()> {
    if native["Id"] != receipt["id"]
        || native["Name"] != format!("/{}", receipt["name"].as_str().ok_or("Helper name")?)
        || native["Image"] != receipt["image"]
        || native["Config"]["Labels"]["examples.owner"] != "pinot-kubernetes"
    {
        return Err("Inspection helper identity/image/label changed; preserve it".into());
    }
    Ok(())
}
fn finish_local_task(lab: &Lab, path: &Path) -> Result<()> {
    let mut receipt: Value = state::read_json(path)?;
    lab.bind(&receipt)?;
    if receipt["state"] == "complete" {
        return completed_helper(&receipt);
    }
    let id=receipt["id"].as_str().ok_or("Ambiguous helper create without a sealed ID requires manual inspection; never adopt by name")?.to_owned();
    if id.len() != 64 || !id.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err("Invalid immutable helper ID".into());
    }
    let rows = lab.run(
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
    let mut found = false;
    for line in rows.lines() {
        let row: Value = serde_json::from_str(line)?;
        let row_id = row["ID"].as_str().ok_or("Container enumeration ID")?;
        let name = row["Names"].as_str().ok_or("Container enumeration name")?;
        if row_id.len() != 64 || !row_id.bytes().all(|v| v.is_ascii_hexdigit()) {
            return Err("Native enumeration did not return immutable full container IDs".into());
        }
        if name == receipt["name"].as_str().ok_or("Helper name")? && row_id != id {
            return Err("Replacement helper name preserved".into());
        }
        if row_id == id {
            if found {
                return Err("Duplicate immutable helper ID".into());
            }
            found = true;
        }
    }
    if found {
        let inspected = lab.json("docker", &["inspect", &id], 30)?;
        if inspected.as_array().is_none_or(|values| values.len() != 1) {
            return Err("Expected one native helper inspection".into());
        }
        helper_identity(&receipt, &inspected[0])?;
        if inspected[0]["State"]["Running"] != false || inspected[0]["State"]["Status"] != "exited"
        {
            return Err(
                "Helper is not exited; leave its original daemon execution untouched".into(),
            );
        }
        let logs = lab.output("docker", &["logs", &id], None, 30, false)?;
        if !logs.status.success() {
            return Err("Unable to capture stopped helper logs; preserve container".into());
        }
        let identity = state::unique_name()?;
        let proof = path.with_extension(format!("recovered-{identity}.inspect"));
        let stdout = path.with_extension(format!("recovered-{identity}.stdout"));
        let stderr = path.with_extension(format!("recovered-{identity}.stderr"));
        state::write_json_once(&proof, &inspected[0])?;
        state::write_once(&stdout, &logs.stdout)?;
        state::write_once(&stderr, &logs.stderr)?;
        receipt["reconciliation"] = json!({"inspection":proof.file_name().and_then(|v|v.to_str()).ok_or("Proof name")?,"inspection_sha256":state::hash_file(&proof)?,"stdout":stdout.file_name().and_then(|v|v.to_str()).ok_or("Logs name")?,"stdout_sha256":state::hash_file(&stdout)?,"stderr":stderr.file_name().and_then(|v|v.to_str()).ok_or("Logs name")?,"stderr_sha256":state::hash_file(&stderr)?,"prior_state":receipt["state"],"original_invocation":"Interrupted/unknown; native exited state does not retroactively prove original caller success"});
        receipt["state"] = "removing".into();
        state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
        lab.run("docker", &["container", "rm", &id], None, 30)?;
    } else if receipt["state"] != "removing" {
        return Err(
            "Helper disappeared without a sealed removal intent; preserve unknown outcome".into(),
        );
    }
    if receipt["reconciliation"].is_null() {
        // The original synchronous path may have removed the native helper immediately
        // before interruption. Its pre-removal captures are the only permitted witness.
        let prior: Value = state::read_json(&path.with_extension("inspect"))?;
        if prior.as_array().is_none_or(|values| values.len() != 1) {
            return Err("Missing pre-removal native helper inspection".into());
        }
        helper_identity(&receipt, &prior[0])?;
        if prior[0]["State"]["Running"] != false || prior[0]["State"]["Status"] != "exited" {
            return Err("Pre-removal helper witness is not exited".into());
        }
        let proof = path.with_extension(format!("recovered-{}.inspect", state::unique_name()?));
        state::write_json_once(&proof, &prior[0])?;
        receipt["reconciliation"] = json!({"inspection":proof.file_name().and_then(|v|v.to_str()).ok_or("Proof name")?,"inspection_sha256":state::hash_file(&proof)?,"stdout":path.with_extension("stdout").file_name().and_then(|v|v.to_str()).ok_or("Logs name")?,"stdout_sha256":state::hash_file(&path.with_extension("stdout"))?,"stderr":path.with_extension("stderr").file_name().and_then(|v|v.to_str()).ok_or("Logs name")?,"stderr_sha256":state::hash_file(&path.with_extension("stderr"))?,"prior_state":"removing","original_invocation":"Interrupted/unknown; removal reconciliation does not retroactively prove caller success"});
        state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
    }
    let evidence = &receipt["reconciliation"];
    for field in ["inspection", "stdout", "stderr"] {
        let name = evidence[field]
            .as_str()
            .ok_or("Missing reconciliation evidence")?;
        if Path::new(name).components().count() != 1 || name.starts_with('.') {
            return Err("Unsafe reconciliation evidence path".into());
        }
        let path = path.parent().ok_or("Helper journal")?.join(name);
        if state::hash_file(&path)? != evidence[format!("{field}_sha256")] {
            return Err("Reconciliation captures changed".into());
        }
    }
    let name = evidence["inspection"]
        .as_str()
        .ok_or("Missing reconciliation inspection")?;
    if Path::new(name).components().count() != 1 || name.starts_with('.') {
        return Err("Unsafe helper reconciliation evidence path".into());
    }
    let proof = path.parent().ok_or("Helper journal")?.join(name);
    if state::hash_file(&proof)? != evidence["inspection_sha256"] {
        return Err("Reconciliation evidence changed".into());
    }
    let native: Value = state::read_json(&proof)?;
    helper_identity(&receipt, &native)?;
    let exit = native["State"]["ExitCode"]
        .as_i64()
        .ok_or("Native helper exit code")?;
    receipt["state"] = "complete".into();
    receipt["final_native_exit_code"] = exit.into();
    state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
    completed_helper(&receipt)
}
fn completed_helper(receipt: &Value) -> Result<()> {
    if let Some(exit) = receipt["final_native_exit_code"].as_i64()
        && exit != 0
    {
        Err(format!("Stopped helper exit {exit}; failure and recovered logs retained").into())
    } else {
        Ok(())
    }
}

/// Re-read each required CRI image on the unchanged node IDs. Digest-addressed
/// content imports may repeat, but a retained aggregate proof is never rewritten.
pub fn verify_imports(lab: &Lab) -> Result<Value> {
    let owner = lab.owner(false)?;
    let imports: Value = state::read_json(&lab.results.join("native-imports.json"))?;
    let arch = lab.run(
        "docker",
        &["version", "--format", "{{.Server.Arch}}"],
        None,
        15,
    )?;
    let mut expected = images(lab)?;
    expected.insert(
        "workload".into(),
        owner["image"]["tag"]
            .as_str()
            .ok_or("Workload image tag")?
            .into(),
    );
    if imports
        .as_object()
        .ok_or("Image import receipt")?
        .keys()
        .ne(expected.keys())
    {
        return Err("Image import role set changed".into());
    }
    let mut verified = serde_json::Map::new();
    for (name, image) in expected {
        let record = &imports[&name];
        let native = lab.json("docker", &["image", "inspect", &image], 30)?;
        if native.as_array().is_none_or(|images| images.len() != 1)
            || native[0]["Id"] != record["docker_image_id"]
            || name == "workload" && record["docker_image_id"] != owner["image"]["docker_image_id"]
        {
            return Err("Pinned source Docker image identity differs from import receipt".into());
        }
        let platform = lab.json(
            "docker",
            &[
                "image",
                "inspect",
                "--platform",
                &format!("linux/{arch}"),
                record["docker_image_id"]
                    .as_str()
                    .ok_or("Source Docker identity")?,
            ],
            30,
        )?;
        if platform.as_array().is_none_or(|images| images.len() != 1) {
            return Err("Expected one current native platform inspection".into());
        }
        let selection: crate::oci_image::SelectedImage =
            serde_json::from_value(record["oci_selection"].clone())?;
        crate::oci_image::verify_selection(
            &selection,
            &record["docker_inspect"],
            &platform[0],
            &arch,
        )?;
        crate::oci_image::verify_selection(
            &selection,
            &record["docker_inspect"],
            &record["platform_docker_inspect"],
            &arch,
        )?;
        if record["docker_inspect"]["Id"] != record["docker_image_id"]
            || record["image_config_digest"] != selection.image_config_digest
            || record["manifest_digest"] != selection.manifest_digest
            || record["platform_request"]
                != json!({"image":record["docker_image_id"],"platform":format!("linux/{arch}")})
        {
            return Err("Retained Docker/platform/OCI identity fields disagree".into());
        }
        let reference = record["reference"]
            .as_str()
            .ok_or("Imported image reference")?;
        let digest = record["manifest_digest"]
            .as_str()
            .ok_or("Imported manifest digest")?;
        if !digest.starts_with("sha256:")
            || digest.len() != 71
            || !digest[7..].bytes().all(|value| value.is_ascii_hexdigit())
            || !reference.ends_with(&format!("@{digest}"))
        {
            return Err("Imported reference is not the sealed manifest digest".into());
        }
        let targets: Vec<_> = if name == "pinot" {
            lab.workers.iter().collect()
        } else {
            vec![&lab.workers[0]]
        };
        let mut nodes = serde_json::Map::new();
        for node in targets {
            lab.owner(false)?;
            let node_id = owner["nodes"][node]["Id"]
                .as_str()
                .ok_or("Owned immutable image-verification node")?;
            let alias = if name == "workload" {
                Some(crate::image_alias::verify(
                    lab, &owner, node, &image, reference, &selection,
                )?)
            } else {
                None
            };
            let actual = crate::image_alias::wait_cri(
                lab,
                node_id,
                reference,
                &selection.image_config_digest,
            )?;
            nodes.insert(node.clone(),json!({"node_id":owner["nodes"][node]["Id"],"native_config_id":actual["status"]["id"],"workload_alias":alias}));
        }
        verified.insert(name,json!({"reference":reference,"docker_image_id":record["docker_image_id"],"image_config_digest":record["image_config_digest"],"nodes":nodes}));
    }
    Ok(verified.into())
}

#[cfg(test)]
mod local_recovery_tests {
    use super::*;
    fn fixture(state_name: &str, exit: i64) -> Result<(Lab, PathBuf, String)> {
        let root = state::test_directory("helper-recovery")?;
        let lab = crate::cluster::fixture(root)?;
        let id = "a".repeat(64);
        let image = format!("sha256:{}", "b".repeat(64));
        let name = "inspection-original";
        let directory = lab.results.join("native-local-tasks");
        fs::create_dir(&directory)?;
        let path = directory.join("inspection.json");
        state::write_json_once(
            &path,
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"state":"created","id":id,"name":name,"image":image,"args":["source"]}),
        )?;
        fs::write(
            lab.root.join("nodes"),
            format!(
                "{}\n",
                json!({"ID":id,"Names":name,"Labels":"examples.owner=pinot-kubernetes"})
            ),
        )?;
        let native = json!({"Id":id,"Name":format!("/{name}"),"Image":image,"Config":{"Labels":{"examples.owner":"pinot-kubernetes"},"Cmd":["source"]},"State":{"Status":state_name,"Running":state_name=="running","ExitCode":exit}});
        fs::write(
            lab.root.join(format!("node-{id}.json")),
            serde_json::to_vec(&json!([native]))?,
        )?;
        fs::write(lab.root.join("helper-logs"), b"native helper output\n")?;
        Ok((lab, path, id))
    }
    #[test]
    fn interrupted_stopped_helper_is_collected_by_id_without_replay() -> Result<()> {
        let (lab, path, _) = fixture("exited", 0)?;
        crate::tasks::finish_tasks(&lab)?;
        let receipt: Value = state::read_json(&path)?;
        assert_eq!(receipt["state"], "complete");
        assert!(
            receipt["reconciliation"]["original_invocation"]
                .as_str()
                .ok_or("scope")?
                .contains("unknown")
        );
        let calls = fs::read_to_string(lab.root.join("calls"))?;
        assert!(
            !calls
                .lines()
                .any(|line| line.starts_with("start ") || line.starts_with("create "))
        );
        assert_eq!(
            fs::read_to_string(lab.root.join("removed-nodes"))?
                .lines()
                .count(),
            1
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn running_or_unidentified_helpers_remain_unmodified() -> Result<()> {
        for (status, missing_id) in [("running", false), ("created", false), ("running", true)] {
            let (lab, path, _) = fixture(status, 0)?;
            if missing_id {
                let mut receipt: Value = state::read_json(&path)?;
                receipt.as_object_mut().ok_or("receipt")?.remove("id");
                state::replace_file(&path, &serde_json::to_vec(&receipt)?)?;
            }
            assert!(crate::tasks::finish_tasks(&lab).is_err());
            assert!(!lab.root.join("removed-nodes").exists());
            assert_ne!(state::read_json::<Value>(&path)?["state"], "complete");
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn known_native_failure_is_retained_on_repeated_finalization() -> Result<()> {
        let (lab, path, _) = fixture("exited", 7)?;
        assert!(crate::tasks::finish_tasks(&lab).is_err());
        assert!(crate::tasks::finish_tasks(&lab).is_err());
        let receipt: Value = state::read_json(&path)?;
        assert_eq!(receipt["state"], "complete");
        assert_eq!(receipt["final_native_exit_code"], 7);
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn absent_helper_after_original_removal_uses_sealed_original_captures() -> Result<()> {
        let (lab, path, id) = fixture("exited", 0)?;
        let native: Value =
            serde_json::from_slice(&fs::read(lab.root.join(format!("node-{id}.json")))?)?;
        state::write_json_once(&path.with_extension("inspect"), &native)?;
        state::write_once(&path.with_extension("stdout"), b"original output")?;
        state::write_once(&path.with_extension("stderr"), b"original diagnostic")?;
        let mut receipt: Value = state::read_json(&path)?;
        receipt["state"] = "removing".into();
        state::replace_file(&path, &serde_json::to_vec(&receipt)?)?;
        fs::write(lab.root.join("nodes"), b"")?;
        crate::tasks::finish_tasks(&lab)?;
        assert_eq!(state::read_json::<Value>(&path)?["state"], "complete");
        assert_eq!(
            fs::read(path.with_extension("stderr"))?,
            b"original diagnostic"
        );
        assert!(!lab.root.join("removed-nodes").exists());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}
