//! Workload Pods are created once and subsequently addressed by recorded UID.
use crate::{
    Result,
    cluster::{Lab, NAMESPACE},
    state,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
pub fn no_pending(lab: &Lab) -> Result<()> {
    for folder in ["native-tasks", "native-local-tasks"] {
        let directory = lab.results.join(folder);
        if !directory.exists() {
            continue;
        }
        state::real_tree(&directory, false)?;
        for e in fs::read_dir(directory)? {
            let p = e?.path();
            state::regular(&p)?;
            if p.extension().is_some_and(|s| s == "json") {
                let task: Value = state::read_json(&p)?;
                lab.bind(&task)?;
                if task["state"] != "complete" {
                    return Err(format!(
                        "Unresolved daemon task {}; preserve its Pod/container and journals",
                        p.display()
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}
pub fn launch(
    lab: &Lab,
    name: &str,
    args: &[&str],
    env: &[(&str, String)],
    native: Option<(&str, &[&str])>,
) -> Result<PathBuf> {
    let _guard = lab.task_lock.lock().map_err(|_| "Task lock poisoned")?;
    let existing = lab.kube(
        &["get", "pod", name, "--ignore-not-found", "-o", "json"],
        None,
        30,
    )?;
    if !existing.trim().is_empty() {
        return Err("Existing Pod name will not be adopted".into());
    }
    let imports: Value = state::read_json(&lab.results.join("native-imports.json"))?;
    let (image, command) = if let Some((role, command)) = native {
        (
            imports[role]["reference"]
                .as_str()
                .ok_or("Pinned native image")?,
            Some(command),
        )
    } else {
        (
            imports["workload"]["reference"]
                .as_str()
                .ok_or("Imported workload image")?,
            None,
        )
    };
    let role = native.map_or("workload", |(role, _)| role);
    let owner: Value = state::read_json(&lab.results.join("native-owner.json"))?;
    let runtime_proof = launch_image_proof(lab, &owner, &imports[role], role, image)?;
    let mut document = pod_document(lab, name, args, image, env, command)?;
    let token = state::unique_name()?;
    document["metadata"]["annotations"]["examples.launch-token"] = token.clone().into();
    let directory = lab.results.join("native-tasks");
    state::real_tree(&directory, true)?;
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{token}.json"));
    state::write_json_once(&path.with_extension("image-proof"), &runtime_proof)?;
    let proof_sha = state::hash_file(&path.with_extension("image-proof"))?;
    let namespace: Value = state::read_json(&lab.results.join("native-namespace.json"))?;
    lab.bind(&namespace)?;
    let current_namespace = crate::deployment::namespace_uid(lab)?.ok_or("Owned namespace")?;
    if namespace["uid"] != current_namespace {
        return Err("Original namespace was replaced before task launch".into());
    }
    let mut receipt = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"namespace_uid":current_namespace,"token":token,"name":name,"image":image,"args":args,"document":document,"runtime_image_proof":runtime_proof,"runtime_image_proof_sha256":proof_sha,"state":"creating"});
    state::write_json_once(&path, &receipt)?;
    let request = lab.document("pod-create", &document)?;
    let pod: Value = serde_json::from_str(&lab.kube(
        &["create", "-f", "-", "-o", "json"],
        Some(&request),
        60,
    )?)?;
    validate(&receipt, &pod, false)?;
    receipt["uid"] = pod["metadata"]["uid"].clone();
    receipt["state"] = "running".into();
    state::replace_file(&path, &serde_json::to_vec_pretty(&receipt)?)?;
    Ok(path)
}
pub fn pod_document(
    lab: &Lab,
    name: &str,
    args: &[&str],
    image: &str,
    env: &[(&str, String)],
    command: Option<&[&str]>,
) -> Result<Value> {
    let uid = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&lab.root)?);
    let mut environment = vec![
        json!({"name":"AWS_EC2_METADATA_DISABLED","value":"true"}),
        json!({"name":"AWS_CONFIG_FILE","value":"/dev/null"}),
        json!({"name":"AWS_SHARED_CREDENTIALS_FILE","value":"/dev/null"}),
    ];
    for (name, value) in env {
        environment.push(json!({"name":name,"value":value}));
    }
    let mut container = json!({"name":"workload","image":image,"imagePullPolicy":"Never","args":args,"env":environment,"resources":{"requests":{"cpu":"100m","memory":"256Mi"},"limits":{"cpu":"1","memory":"1Gi"}},"securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},"volumeMounts":[{"name":"journal","mountPath":"/journal"},{"name":"config","mountPath":"/config","readOnly":true}]});
    if let Some(command) = command {
        container["command"] = json!(command);
    }
    Ok(
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":name,"namespace":NAMESPACE,"labels":{"app":"delivery-workload","examples.owner":"pinot-native"},"annotations":{}},"spec":{"nodeSelector":{"kubernetes.io/hostname":lab.workers[0]},"restartPolicy":"Never","terminationGracePeriodSeconds":20,"automountServiceAccountToken":false,"securityContext":{"runAsUser":uid,"runAsGroup":0},"tolerations":[{"key":"node.kubernetes.io/not-ready","operator":"Exists","effect":"NoExecute","tolerationSeconds":600},{"key":"node.kubernetes.io/unreachable","operator":"Exists","effect":"NoExecute","tolerationSeconds":600}],"containers":[container],"volumes":[{"name":"journal","hostPath":{"path":"/journal","type":"Directory"}},{"name":"config","configMap":{"name":"delivery-config"}}]}}),
    )
}
pub fn validate(receipt: &Value, pod: &Value, uid: bool) -> Result<()> {
    if pod["spec"]["containers"]
        .as_array()
        .is_none_or(|containers| containers.len() != 1)
        || pod["metadata"]["name"] != receipt["name"]
        || pod["metadata"]["namespace"] != NAMESPACE
        || pod["metadata"]["annotations"]["examples.launch-token"] != receipt["token"]
        || pod["spec"]["containers"][0]["image"] != receipt["image"]
        || pod["spec"]["containers"][0]["args"] != receipt["args"]
        || uid && pod["metadata"]["uid"] != receipt["uid"]
    {
        return Err("Workload Pod identity/spec differs from launch receipt".into());
    }
    if pod["metadata"]["uid"].as_str().is_none_or(str::is_empty) {
        return Err("Pod UID missing".into());
    }
    if let Some(statuses) = pod["status"]["containerStatuses"].as_array() {
        if statuses.is_empty()
            && pod["status"]["phase"] != "Running"
            && pod["status"]["phase"] != "Succeeded"
        {
            return Ok(());
        }
        if statuses.len() != 1 {
            return Err("Unexpected workload container count".into());
        }
        let actual = statuses[0]["imageID"].as_str().unwrap_or("");
        if !actual.is_empty() {
            validate_runtime_image(receipt, pod, actual)?;
        } else if pod["status"]["phase"] == "Succeeded" || pod["status"]["phase"] == "Running" {
            return Err("Executing/completed Pod lacks native runtime image identity".into());
        }
    } else if pod["status"]["phase"] == "Succeeded" || pod["status"]["phase"] == "Running" {
        return Err("Executing/completed Pod lacks container image status".into());
    }
    Ok(())
}
pub fn status(lab: &Lab, path: &Path) -> Result<Value> {
    let receipt: Value = state::read_json(path)?;
    lab.bind(&receipt)?;
    verify_launch_image(lab, path, &receipt)?;
    if crate::deployment::namespace_uid(lab)?.as_deref() != receipt["namespace_uid"].as_str() {
        return Err("Task namespace replaced".into());
    }
    let pod: Value = serde_json::from_str(&lab.kube(
        &[
            "get",
            "pod",
            receipt["name"].as_str().ok_or("task name")?,
            "-o",
            "json",
        ],
        None,
        30,
    )?)?;
    validate(&receipt, &pod, true)?;
    Ok(pod)
}
pub fn finish(lab: &Lab, path: &Path, seconds: u64) -> Result<String> {
    let mut receipt: Value = state::read_json(path)?;
    lab.bind(&receipt)?;
    verify_launch_image(lab, path, &receipt)?;
    if receipt["state"] == "complete" {
        let pod: Value = state::read_json(&path.with_extension("pod"))?;
        validate(&receipt, &pod, true)?;
        if pod["status"]["phase"] != "Succeeded" {
            return Err("Original task failed; retained outcome unchanged".into());
        }
        return Ok(fs::read_to_string(path.with_extension("stdout"))?);
    }
    if receipt["state"] == "creating" {
        return Err(
            "Ambiguous Pod create has no sealed UID; inspect rather than adopt by name".into(),
        );
    }
    if receipt["state"] == "removing" {
        let pod: Value = state::read_json(&path.with_extension("pod"))?;
        validate(&receipt, &pod, true)?;
        let name = receipt["name"].as_str().ok_or("Pod name")?;
        let current = lab.kube(
            &["get", "pod", name, "--ignore-not-found", "-o", "json"],
            None,
            30,
        )?;
        if current.trim().is_empty() {
            receipt["state"] = "complete".into();
            state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
            return finish(lab, path, seconds);
        }
    }
    let until = Instant::now() + Duration::from_secs(seconds);
    let pod = loop {
        lab.runner.check()?;
        let pod = status(lab, path)?;
        if ["Succeeded", "Failed"]
            .iter()
            .any(|v| pod["status"]["phase"] == *v)
        {
            break pod;
        }
        if Instant::now() >= until {
            return Err("Workload Pod deadline; preserve ambiguous effects and receipt".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let name = receipt["name"].as_str().ok_or("Pod name")?.to_owned();
    let logs = lab.kube(&["logs", &name], None, 30)?;
    state::write_once(&path.with_extension("stdout"), logs.as_bytes())?;
    state::write_json_once(&path.with_extension("pod"), &pod)?;
    receipt["state"] = "removing".into();
    state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
    let options = lab.document(
        "pod-delete",
        &json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":receipt["uid"]}}),
    )?;
    lab.kube(
        &[
            "delete",
            "--raw",
            &format!("/api/v1/namespaces/{NAMESPACE}/pods/{name}"),
            "-f",
            "-",
        ],
        Some(&options),
        30,
    )?;
    lab.kube(
        &[
            "wait",
            "--for=delete",
            &format!("pod/{name}"),
            "--timeout=60s",
        ],
        None,
        70,
    )?;
    receipt["state"] = "complete".into();
    state::replace_file(path, &serde_json::to_vec_pretty(&receipt)?)?;
    if pod["status"]["phase"] != "Succeeded" {
        return Err("Workload task failed; logs/Pod metadata and case witnesses retained".into());
    }
    Ok(logs)
}
pub fn workload(lab: &Lab, args: &[&str]) -> Result<String> {
    let name = format!("tool-{}", state::now()?);
    let task = launch(lab, &name, args, &[], None)?;
    finish(lab, &task, 240)
}
pub fn finish_tasks(lab: &Lab) -> Result<()> {
    let directory = lab.results.join("native-tasks");
    state::real_tree(&directory, true)?;
    let mut errors = Vec::new();
    let entries = if directory.exists() {
        Some(fs::read_dir(directory)?)
    } else {
        None
    };
    for entry in entries.into_iter().flatten() {
        let path = entry?.path();
        if path.extension().is_some_and(|s| s == "json") {
            let task: Value = state::read_json(&path)?;
            if task["state"] != "complete"
                && let Err(e) = finish(lab, &path, 0)
            {
                errors.push(e.to_string());
            }
        }
    }
    if let Err(error) = crate::tools::finish_local_tasks(lab) {
        errors.push(error.to_string());
    }
    if !errors.is_empty() {
        return Err(errors.join("\n").into());
    }
    Ok(())
}

fn launch_image_proof(
    lab: &Lab,
    owner: &Value,
    record: &Value,
    role: &str,
    image: &str,
) -> Result<Value> {
    let selected: crate::oci_image::SelectedImage =
        serde_json::from_value(record["oci_selection"].clone())?;
    let candidates = crate::oci_image::runtime_targets(
        &selected,
        &record["docker_inspect"],
        &record["platform_docker_inspect"],
        &selected.architecture,
    )?;
    let mut proof = crate::image_alias::runtime_references(
        lab,
        owner,
        &lab.workers[0],
        image,
        &selected,
        &candidates,
    )?;
    proof["role"] = role.into();
    proof["import_receipt_sha256"] =
        state::hash_file(&lab.results.join("native-imports.json"))?.into();
    use sha2::{Digest, Sha256};
    proof["oci_proof_sha256"] =
        format!("{:x}", Sha256::digest(serde_json::to_vec(&selected)?)).into();
    Ok(proof)
}
fn verify_launch_image(lab: &Lab, path: &Path, receipt: &Value) -> Result<()> {
    let proof_path = path.with_extension("image-proof");
    if state::hash_file(&proof_path)? != receipt["runtime_image_proof_sha256"]
        || state::read_json::<Value>(&proof_path)? != receipt["runtime_image_proof"]
    {
        return Err("Sealed launch image proof changed".into());
    }
    let proof = &receipt["runtime_image_proof"];
    if state::hash_file(&lab.results.join("native-imports.json"))? != proof["import_receipt_sha256"]
    {
        return Err("Original image-import proof changed during task".into());
    }
    Ok(())
}
fn validate_runtime_image(receipt: &Value, pod: &Value, actual: &str) -> Result<()> {
    let proof = &receipt["runtime_image_proof"];
    if proof["requested_image"] != receipt["image"] || pod["spec"]["nodeName"] != proof["node"] {
        return Err("Pod runtime image proof/spec/node mismatch".into());
    }
    let expected = proof["image_config_digest"]
        .as_str()
        .ok_or("Proven image configuration")?;
    let identity = proof["identities"].get(actual).ok_or(
        "Native runtime image is not an authenticated same-repository manifest/index identity",
    )?;
    let requested = receipt["image"].as_str().ok_or("Requested image")?;
    let (repository, _) = requested
        .split_once('@')
        .ok_or("Requested manifest reference")?;
    let (actual_repository, digest) = actual
        .split_once('@')
        .ok_or("Runtime manifest/index reference")?;
    let media = identity["target"]["media_type"]
        .as_str()
        .ok_or("Runtime descriptor media type")?;
    let media_ok = match identity["kind"].as_str() {
        Some("manifest") => [
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v2+json",
        ]
        .contains(&media),
        Some("index") => [
            "application/vnd.oci.image.index.v1+json",
            "application/vnd.docker.distribution.manifest.list.v2+json",
        ]
        .contains(&media),
        _ => false,
    };
    if repository != actual_repository
        || identity["target"]["reference"] != actual
        || identity["target"]["digest"] != digest
        || identity["cri_configuration_id"] != expected
        || !media_ok
    {
        return Err(
            "Runtime reference/native configuration disagrees with sealed launch proof".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn producer_environment_is_rendered_without_command_override() -> Result<()> {
        let root = state::test_directory("pod-template")?;
        let lab = crate::cluster::fixture(root)?;
        let value = pod_document(
            &lab,
            "producer",
            &["produce", "100"],
            "example@sha256:abc",
            &[("PRODUCER_BATCH_ROWS", "128".into())],
            None,
        )?;
        let container = &value["spec"]["containers"][0];
        assert!(container.get("command").is_none());
        assert!(
            container["env"]
                .as_array()
                .ok_or("env")?
                .iter()
                .any(|v| v["name"] == "PRODUCER_BATCH_ROWS" && v["value"] == "128")
        );
        assert_eq!(value["spec"]["automountServiceAccountToken"], false);
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn pod_uid_token_image_and_args_are_independent_identity_checks() -> Result<()> {
        let receipt = json!({"name":"worker","token":"original","uid":"original-uid","image":"example@sha256:abc","args":["produce","100"]});
        let pod = json!({"metadata":{"name":"worker","namespace":NAMESPACE,"uid":"original-uid","annotations":{"examples.launch-token":"original"}},"spec":{"containers":[{"image":"example@sha256:abc","args":["produce","100"]}]}});
        validate(&receipt, &pod, true)?;
        for field in ["uid", "token", "image", "args"] {
            let mut altered = pod.clone();
            match field {
                "uid" => altered["metadata"]["uid"] = "replacement".into(),
                "token" => {
                    altered["metadata"]["annotations"]["examples.launch-token"] = "another".into()
                }
                "image" => altered["spec"]["containers"][0]["image"] = "unowned@sha256:def".into(),
                _ => altered["spec"]["containers"][0]["args"] = json!(["different"]),
            };
            assert!(validate(&receipt, &altered, true).is_err());
        }
        Ok(())
    }
}

#[cfg(test)]
mod runtime_identity_tests {
    use super::*;
    fn fixture() -> (Value, Value, String, String) {
        let repo = "docker.io/library/pinot-fixture-workload";
        let manifest = "sha256:fda517b8f1e6ac2588999e648a60234510f643daa17b332a1d8aa2e6e15e124d";
        let index = "sha256:a92bac1335169ab27686d31b596b27aaa0e97ef249a0e0c3c86030ad6768da0c";
        let config = "sha256:dacccf17f15258c697f1dd9f704421d5e5e4f9f88b203b2f0c5e99d97b295682";
        let requested = format!("{repo}@{manifest}");
        let reported = format!("{repo}@{index}");
        let proof = json!({"requested_image":requested,"node":"owned-worker","image_config_digest":config,"identities":{requested.clone():{"kind":"manifest","target":{"reference":requested,"digest":manifest,"media_type":"application/vnd.oci.image.manifest.v1+json"},"cri_configuration_id":config},reported.clone():{"kind":"index","target":{"reference":reported,"digest":index,"media_type":"application/vnd.oci.image.index.v1+json"},"cri_configuration_id":config}}});
        let receipt = json!({"name":"owned-task","token":"original","uid":"owned-uid","image":requested,"args":["source"],"runtime_image_proof":proof});
        let pod = json!({"metadata":{"name":"owned-task","namespace":NAMESPACE,"uid":"owned-uid","annotations":{"examples.launch-token":"original"}},"spec":{"nodeName":"owned-worker","containers":[{"name":"workload","image":requested,"args":["source"]}]},"status":{"phase":"Succeeded","containerStatuses":[{"name":"workload","imageID":reported,"containerID":"containerd://owned-container","state":{"terminated":{"exitCode":0}}}]}});
        (receipt, pod, reported, config.into())
    }
    #[test]
    fn observed_manifest_spec_and_wrapper_index_runtime_shape_is_accepted() -> Result<()> {
        let (receipt, mut pod, _, _) = fixture();
        validate(&receipt, &pod, true)?;
        pod["status"]["containerStatuses"][0]["imageID"] = receipt["image"].clone();
        validate(&receipt, &pod, true)?;
        Ok(())
    }
    #[test]
    fn wrong_repository_unknown_index_config_id_and_bad_native_binding_are_rejected() -> Result<()>
    {
        let (receipt, pod, reported, config) = fixture();
        for actual in [
            format!(
                "docker.io/foreign/workload@{}",
                reported.split_once('@').ok_or("index")?.1
            ),
            format!(
                "docker.io/library/pinot-fixture-workload@sha256:{}",
                "b".repeat(64)
            ),
            config,
        ] {
            let mut bad = pod.clone();
            bad["status"]["containerStatuses"][0]["imageID"] = actual.into();
            assert!(validate(&receipt, &bad, true).is_err());
        }
        let mut omitted = receipt.clone();
        omitted["runtime_image_proof"]["identities"]
            .as_object_mut()
            .ok_or("identities")?
            .remove(&reported);
        assert!(validate(&omitted, &pod, true).is_err());
        let mut bad = receipt.clone();
        bad["runtime_image_proof"]["identities"][&reported]["cri_configuration_id"] =
            "sha256:wrong".into();
        assert!(validate(&bad, &pod, true).is_err());
        let mut bad = pod.clone();
        bad["spec"]["nodeName"] = "foreign-worker".into();
        assert!(validate(&receipt, &bad, true).is_err());
        Ok(())
    }
    #[test]
    fn immutable_launch_proof_cannot_be_replaced_by_expanded_allow_list() -> Result<()> {
        let root = state::test_directory("launch-proof")?;
        let lab = crate::cluster::fixture(root)?;
        let path = lab.results.join("task.json");
        let (mut receipt, _, _, _) = fixture();
        fs::write(lab.results.join("native-imports.json"), b"{}")?;
        receipt["runtime_image_proof"]["import_receipt_sha256"] =
            state::hash_file(&lab.results.join("native-imports.json"))?.into();
        state::write_json_once(
            &path.with_extension("image-proof"),
            &receipt["runtime_image_proof"],
        )?;
        receipt["runtime_image_proof_sha256"] =
            state::hash_file(&path.with_extension("image-proof"))?.into();
        verify_launch_image(&lab, &path, &receipt)?;
        receipt["runtime_image_proof"]["identities"]["unverified-index"] = json!({});
        assert!(verify_launch_image(&lab, &path, &receipt).is_err());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}
