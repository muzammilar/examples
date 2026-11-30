//! UID-fenced namespace teardown and resumable, evidence-first cluster destruction.
use crate::{
    Result,
    cluster::{Lab, NAMESPACE},
    deployment, history, state, tasks,
};
use serde_json::{Value, json};
use std::os::unix::fs::DirBuilderExt;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}
fn receipt(lab: &Lab, name: &str) -> Result<Value> {
    let value = state::read_json(&lab.results.join(name))?;
    lab.bind(&value)?;
    Ok(value)
}
fn check_proof(directory: &Path, intent: &Value) -> Result<()> {
    history::check_proof(directory, intent["proof"].as_str().ok_or("Source proof")?)
}

pub fn down(lab: &Lab) -> Result<()> {
    let pending = lab.results.join("native-teardown-intent.json");
    if lab.results.join("native-cleanup-complete.json").exists() {
        return completed(lab).map(|_| ());
    }
    let intent = if exists(&pending) {
        receipt(lab, "native-teardown-intent.json")?
    } else {
        lab.ready()?;
        tasks::no_pending(lab)?;
        let proof = history::verify_all(lab)?;
        let owner = lab.owner(false)?;
        let namespace: Value = state::read_json(&lab.results.join("native-namespace.json"))?;
        let value = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"owner":owner,"namespace":namespace,"proof":proof});
        state::write_json_once(&pending, &value)?;
        value
    };
    check_proof(&lab.results, &intent)?;
    let owner = lab.owner(false)?;
    if owner != intent["owner"] {
        return Err("Teardown ownership receipt changed".into());
    }
    if let Some(uid) = deployment::namespace_uid(lab)? {
        if Some(uid.as_str()) != intent["namespace"]["uid"].as_str() {
            return Err("Replacement Namespace preserved".into());
        }
        deployment::guard(lab)?;
        namespace_pods(lab)?;
        let options = lab.document(
            "namespace-delete",
            &json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":uid}}),
        )?;
        lab.kube(
            &[
                "delete",
                "--raw",
                &format!("/api/v1/namespaces/{NAMESPACE}"),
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
                &format!("namespace/{NAMESPACE}"),
                "--timeout=180s",
            ],
            None,
            190,
        )?;
    }
    check_proof(&lab.results, &intent)?;
    state::write_json_once(
        &lab.results.join("native-verified-down"),
        &json!({"generation":intent["generation"],"proof":intent["proof"],"namespace_uid":intent["namespace"]["uid"]}),
    )?;
    Ok(())
}

/// A Namespace is a deletion boundary. Reject bare/unowned Pods before deleting it.
fn namespace_pods(lab: &Lab) -> Result<()> {
    let objects: Value = serde_json::from_str(&lab.kube(
        &["get", "pods,replicasets,jobs,statefulsets", "-o", "json"],
        None,
        30,
    )?)?;
    let items = objects["items"]
        .as_array()
        .ok_or("Namespaced ownership graph")?;
    let deployment: Value = state::read_json(&lab.results.join("native-deployment.json"))?;
    let sealed = deployment["inventory"]["objects"]
        .as_object()
        .ok_or("Original controller identities")?;
    let mut known = sealed
        .iter()
        .filter(|(kind, _)| {
            kind.starts_with("Deployment/")
                || kind.starts_with("StatefulSet/")
                || kind.starts_with("Job/")
        })
        .filter_map(|(_, uid)| uid.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for object in items.iter().filter(|v| v["kind"] == "ReplicaSet") {
        let owned = object["metadata"]["ownerReferences"]
            .as_array()
            .is_some_and(|owners| {
                owners.iter().any(|owner| {
                    owner["controller"] == true
                        && owner["kind"] == "Deployment"
                        && owner["uid"].as_str().is_some_and(|id| known.contains(id))
                })
            });
        if owned {
            known.insert(object["metadata"]["uid"].as_str().ok_or("ReplicaSet UID")?);
        }
    }
    for pod in items.iter().filter(|v| v["kind"] == "Pod") {
        let owners = pod["metadata"]["ownerReferences"]
            .as_array()
            .ok_or("Bare Pod blocks Namespace destruction")?;
        if !owners.iter().any(|v| {
            v["controller"] == true && v["uid"].as_str().is_some_and(|id| known.contains(id))
        }) {
            return Err("Unowned Pod blocks Namespace destruction".into());
        }
    }
    Ok(())
}

fn source_entries(lab: &Lab) -> Result<BTreeMap<String, Value>> {
    let mut entries = BTreeMap::new();
    for item in fs::read_dir(&lab.results)? {
        let path = item?.path();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("UTF8 result name")?;
        if !name.starts_with("native-")
            || [
                "native-kubeconfig",
                "native-retired",
                "native-report.json",
                "native-import-recovery.log",
                "native-destroy-intent.json",
                "native-cleanup-complete.json",
            ]
            .contains(&name)
        {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        state::real_tree(&path, false)?;
        let value = if metadata.is_dir() {
            json!({"kind":"directory","files":state::evidence_tree(&path)?})
        } else if metadata.is_file() {
            json!({"kind":"file","sha256":state::hash_file(&path)?})
        } else {
            return Err("Nonregular native evidence entry".into());
        };
        entries.insert(name.into(), value);
    }
    for required in [
        "native-owner.json",
        "native-state",
        "native-case-inventory.json",
        "native-control-case",
        "native-deployment.json",
        "native-namespace.json",
        "native-imports.json",
        "native-workload-build.json",
        "native-verified-down",
        "native-teardown-intent.json",
    ] {
        if !entries.contains_key(required) {
            return Err(format!("Missing required evidence before destroy: {required}").into());
        }
    }
    Ok(entries)
}
fn archive_path(lab: &Lab, intent: &Value) -> Result<PathBuf> {
    let generation = intent["generation"].as_str().ok_or("Generation")?;
    if generation.is_empty() || !generation.bytes().all(|v| v.is_ascii_digit() || v == b'-') {
        return Err("Unsafe generation path".into());
    }
    Ok(lab.results.join("native-retired").join(generation))
}
fn expected_file(directory: &Path, name: &str, sha: &str) -> Result<()> {
    if state::hash_file(&directory.join(name))? != sha {
        return Err(format!("Reserved evidence changed: {name}").into());
    }
    Ok(())
}
fn validate_entries(directory: &Path, intent: &Value) -> Result<()> {
    for (name, entry) in intent["entries"].as_object().ok_or("Reserved evidence")? {
        safe_relative(name)?;
        let path = directory.join(name);
        state::real_tree(&path, false)?;
        if entry["kind"] == "file" {
            expected_file(directory, name, entry["sha256"].as_str().ok_or("Hash")?)?
        } else if entry["kind"] == "directory" {
            if state::evidence_tree(&path)? != entry["files"] {
                return Err("Reserved evidence directory changed".into());
            }
        } else {
            return Err("Unknown archive entry type".into());
        }
    }
    Ok(())
}
fn archive(lab: &Lab, intent: &Value) -> Result<PathBuf> {
    let target = archive_path(lab, intent)?;
    let parent = target.parent().ok_or("archive parent")?;
    state::real_tree(parent, true)?;
    fs::create_dir_all(parent)?;
    if !exists(&target) {
        fs::DirBuilder::new().mode(0o700).create(&target)?;
        fs::File::open(parent)?.sync_all()?;
    }
    state::real_tree(&target, false)?;
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(&target)?;
    if metadata.mode() & 0o777 != 0o700 || metadata.uid() != fs::metadata(&lab.results)?.uid() {
        return Err(
            "Archive reservation is not a private directory owned by this example's user".into(),
        );
    }
    // Reservation was sealed before mkdir. An existing directory is acceptable only
    // when empty or already containing exactly this reservation's copied evidence.
    let allowed = intent["entries"].as_object().ok_or("Archive entries")?;
    for item in fs::read_dir(&target)? {
        let p = item?.path();
        let n = p
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("archive name")?;
        if !allowed.contains_key(n)
            && ![
                "archive-reservation.json",
                "native-destroy-intent.json",
                "cleanup-complete.json",
            ]
            .contains(&n)
            && !n.starts_with(".controller-")
        {
            return Err("Unrelated archive content preserved".into());
        }
        state::real_tree(&p, false)?;
        if n.starts_with(".controller-") {
            state::regular(&p)?;
        }
    }
    state::write_json_once(&target.join("archive-reservation.json"), intent)?;
    for (name, entry) in allowed {
        let src = lab.results.join(name);
        if entry["kind"] == "directory" && exists(&src) {
            active_subset(&src, &entry["files"])?;
        }
        let dst = target.join(name);
        if entry["kind"] == "file" {
            let sha = entry["sha256"].as_str().ok_or("hash")?;
            if exists(&src) {
                expected_file(&lab.results, name, sha)?;
                if !exists(&dst) {
                    fs::hard_link(&src, &dst)?;
                    fs::File::open(&target)?.sync_all()?;
                }
            }
            expected_file(&target, name, sha)?;
        } else {
            state::real_tree(&dst, true)?;
            fs::create_dir_all(&dst)?;
            for (relative, hash) in entry["files"]
                .as_object()
                .ok_or("Reserved directory files")?
            {
                safe_relative(relative)?;
                if hash.is_null() {
                    let directory = dst.join(relative);
                    state::real_tree(&directory, true)?;
                    fs::create_dir_all(directory)?;
                    continue;
                }
                let from = src.join(relative);
                let to = dst.join(relative);
                if exists(&from) {
                    if state::hash_file(&from)? != hash.as_str().ok_or("Reserved file hash")? {
                        return Err("Source file changed during archival".into());
                    }
                    state::real_tree(&to, true)?;
                    fs::create_dir_all(to.parent().ok_or("file parent")?)?;
                    if !exists(&to) {
                        fs::hard_link(&from, &to)?;
                        fs::File::open(to.parent().ok_or("file parent")?)?.sync_all()?;
                    }
                }
                if state::hash_file(&to)? != hash.as_str().ok_or("Reserved file hash")? {
                    return Err("Archived file missing/changed".into());
                }
            }
        }
    }
    validate_entries(&target, intent)?;
    check_proof(&target, intent)?;
    state::write_json_once(&target.join("native-destroy-intent.json"), intent)?;
    Ok(target)
}

pub fn destroy(lab: &Lab) -> Result<()> {
    if exists(&lab.results.join("native-cleanup-complete.json")) {
        return completed(lab).map(|_| ());
    }
    let pending = lab.results.join("native-destroy-intent.json");
    let intent = if exists(&pending) {
        receipt(lab, "native-destroy-intent.json")?
    } else {
        down(lab)?;
        let teardown = receipt(lab, "native-teardown-intent.json")?;
        let owner = lab.owner(false)?;
        let value = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"owner":owner,"proof":teardown["proof"],"entries":source_entries(lab)?,"kubeconfig_sha256":state::hash_file(&lab.kubeconfig())?});
        let target = archive_path(lab, &value)?;
        if exists(&target) {
            return Err("Archive collision; preserve unrelated directory".into());
        }
        state::write_json_once(&pending, &value)?;
        value
    };
    lab.bind(&intent)?;
    let target = archive(lab, &intent)?;
    // All reserved witnesses are validated before the first destructive native call.
    let actual = lab.nodes()?;
    crate::cluster::verify_node_set(&actual, &intent["owner"]["nodes"], true)?;
    crate::cluster::verify_volumes(lab, &intent["owner"]["volumes"], true)?;
    for node in actual.values() {
        let id = node["Id"].as_str().ok_or("Owned node ID")?;
        lab.run("docker", &["container", "rm", "--force", id], None, 90)?;
    }
    if !lab.nodes()?.is_empty() {
        return Err("Owned nodes still exist".into());
    }
    for (name, identity) in intent["owner"]["volumes"]
        .as_object()
        .ok_or("Owned volumes")?
    {
        let present = lab.run(
            "docker",
            &["volume", "ls", "--format", "{{.Name}}"],
            None,
            30,
        )?;
        if !present.lines().any(|v| v == name) {
            continue;
        }
        crate::cluster::verify_volumes(lab, &json!({name:identity}), false)?;
        let holders = lab.run(
            "docker",
            &[
                "container",
                "ls",
                "--all",
                "--filter",
                &format!("volume={name}"),
                "--format",
                "{{.ID}}",
            ],
            None,
            30,
        )?;
        if !holders.trim().is_empty() {
            return Err("Foreign volume holder preserved".into());
        }
        lab.run("docker", &["volume", "rm", name], None, 30)?;
    }
    if exists(&lab.kubeconfig()) {
        if state::hash_file(&lab.kubeconfig())? != intent["kubeconfig_sha256"] {
            return Err("Replacement private kubeconfig preserved".into());
        }
        state::remove(&lab.kubeconfig())?;
    }
    validate_entries(&target, &intent)?;
    check_proof(&target, &intent)?;
    let complete = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":intent["generation"],"passed":true,"archive":target,"proof":intent["proof"],"reservation":intent});
    state::write_json_once(&target.join("cleanup-complete.json"), &complete)?;
    // Removal is idempotent: every remaining source is validated against its archive
    // before deleting the active copy. A completed receipt never trusts a new daemon.
    state::write_json_once(&lab.results.join("native-cleanup-complete.json"), &complete)?;
    remove_active(lab, &complete["reservation"])?;
    Ok(())
}
fn remove_active(lab: &Lab, intent: &Value) -> Result<()> {
    for (name, entry) in intent["entries"].as_object().ok_or("entries")? {
        let path = lab.results.join(name);
        if !exists(&path) {
            continue;
        }
        if entry["kind"] == "file" {
            expected_file(&lab.results, name, entry["sha256"].as_str().ok_or("hash")?)?;
            state::remove(&path)?;
        } else {
            let remaining = active_subset(&path, &entry["files"])?;
            for (relative, value) in remaining.as_object().ok_or("Remaining evidence")? {
                if !value.is_null() {
                    state::remove(&path.join(relative))?;
                }
            }
            remove_empty_directories(&path)?;
            fs::File::open(&lab.results)?.sync_all()?;
        }
    }
    let intent_path = lab.results.join("native-destroy-intent.json");
    if exists(&intent_path) {
        let current: Value = state::read_json(&intent_path)?;
        if current != *intent {
            return Err("Destroy intent changed".into());
        }
        state::remove(&intent_path)?;
    }
    Ok(())
}
fn completed(lab: &Lab) -> Result<Value> {
    let value = receipt(lab, "native-cleanup-complete.json")?;
    let intent = &value["reservation"];
    lab.bind(intent)?;
    let target = archive_path(lab, intent)?;
    if value["archive"] != target.to_str().ok_or("archive")? || value["passed"] != true {
        return Err("Cleanup receipt archive mismatch".into());
    }
    validate_entries(&target, intent)?;
    check_proof(&target, intent)?;
    if !lab.nodes()?.is_empty() {
        return Err("Native nodes appeared after cleanup".into());
    }
    let volumes = lab.run(
        "docker",
        &["volume", "ls", "--format", "{{.Name}}"],
        None,
        30,
    )?;
    if intent["owner"]["volumes"]
        .as_object()
        .ok_or("Owned volume identities")?
        .keys()
        .any(|name| volumes.lines().any(|line| line == name))
    {
        return Err("Expected owned volume absence after cleanup".into());
    }
    remove_active(lab, intent)?;
    Ok(value)
}
pub fn prepare_next(lab: &Lab) -> Result<()> {
    if exists(&lab.results.join("native-cleanup-complete.json")) {
        let value = completed(lab)?;
        let target = archive_path(lab, &value["reservation"])?;
        state::write_json_once(&target.join("cleanup-complete.json"), &value)?;
        state::remove(&lab.results.join("native-cleanup-complete.json"))?;
    }
    Ok(())
}

fn safe_relative(name: &str) -> Result<()> {
    if name.is_empty()
        || Path::new(name)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("Unsafe reserved evidence path".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn fixture() -> Result<Lab> {
        let root = state::test_directory("cleanup")?;
        let lab = crate::cluster::fixture(root)?;
        fs::write(lab.kubeconfig(), b"owned configuration")?;
        let profile = json!({"clusters":[{"name":lab.cluster,"cluster":{"server":"https://127.0.0.1:12345","certificate-authority-data":"fake-ca"}}],"contexts":[{"name":lab.context,"context":{"cluster":lab.cluster}}]});
        fs::write(lab.root.join("profile"), serde_json::to_vec(&profile)?)?;
        fs::write(
            lab.root.join("system"),
            b"{\"metadata\":{\"uid\":\"system-original\"}}",
        )?;
        let owner = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":"123-1-1","nodes":{},"volumes":{},"api_profile":lab.config_profile()?,"kubeconfig_sha256":state::hash_file(&lab.kubeconfig())?,"kube_system_uid":"system-original"});
        state::write_json_once(&lab.results.join("native-owner.json"), &owner)?;
        history::completed_fixture(&lab.results, "100")?;
        let namespace = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"uid":"namespace-original"});
        state::write_json_once(&lab.results.join("native-namespace.json"), &namespace)?;
        state::write_json_once(
            &lab.results.join("native-deployment.json"),
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"inventory":{"objects":{},"claims":{}}}),
        )?;
        state::write_once(&lab.results.join("native-control-case"), b"100")?;
        for name in ["native-imports.json", "native-workload-build.json"] {
            state::write_json_once(&lab.results.join(name), &json!({}))?;
        }
        state::write_json_once(
            &lab.results.join("native-teardown-intent.json"),
            &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":"123-1-1","owner":owner,"namespace":namespace,"proof":history::proof(&lab.results)?}),
        )?;
        Ok(lab)
    }
    #[test]
    fn namespace_deletion_retry_keeps_exact_source_and_uid() -> Result<()> {
        let lab = fixture()?;
        fs::write(
            lab.root.join("namespace"),
            b"{\"metadata\":{\"uid\":\"namespace-original\"}}",
        )?;
        down(&lab)?;
        down(&lab)?;
        let options: Value = serde_json::from_slice(&fs::read(lab.root.join("delete-options"))?)?;
        assert_eq!(options["preconditions"]["uid"], "namespace-original");
        let calls = fs::read_to_string(lab.root.join("calls"))?;
        assert!(!calls.lines().any(|line| line.starts_with("uninstall ")));
        assert_eq!(
            calls
                .matches("delete --raw /api/v1/namespaces/pinot-lab")
                .count(),
            1
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn unowned_pod_prevents_namespace_deletion() -> Result<()> {
        let lab = fixture()?;
        fs::write(
            lab.root.join("namespace"),
            b"{\"metadata\":{\"uid\":\"namespace-original\"}}",
        )?;
        fs::write(
            lab.root.join("pod-graph"),
            serde_json::to_vec(
                &json!({"items":[{"kind":"Pod","metadata":{"name":"foreign","uid":"foreign-uid"}}]}),
            )?,
        )?;
        assert!(down(&lab).is_err());
        assert!(!lab.root.join("delete-options").exists());
        assert!(
            lab.results
                .join("native-state/cases/100/producer.jsonl")
                .exists()
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn replacement_namespace_and_source_changes_prevent_deletion() -> Result<()> {
        for changed_source in [false, true] {
            let lab = fixture()?;
            if changed_source {
                fs::write(
                    lab.results.join("native-state/cases/100/producer.jsonl"),
                    b"corrupt\n",
                )?;
            } else {
                fs::write(
                    lab.root.join("namespace"),
                    b"{\"metadata\":{\"uid\":\"replacement\"}}",
                )?;
            }
            assert!(down(&lab).is_err());
            assert!(!lab.root.join("delete-options").exists());
            assert!(lab.results.join("native-state").exists());
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn cleanup_archives_exact_witnesses_and_repeated_completion_validates_them() -> Result<()> {
        let lab = fixture()?;
        destroy(&lab)?;
        destroy(&lab)?;
        let complete: Value = state::read_json(&lab.results.join("native-cleanup-complete.json"))?;
        let target = archive_path(&lab, &complete["reservation"])?;
        assert!(
            target
                .join("native-state/cases/100/producer.jsonl")
                .is_file()
        );
        assert!(!lab.results.join("native-owner.json").exists());
        fs::write(
            target.join("native-state/cases/100/producer.jsonl"),
            b"changed\n",
        )?;
        assert!(destroy(&lab).is_err());
        assert!(lab.results.join("native-cleanup-complete.json").exists());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn historical_import_diagnostic_stays_at_original_path_through_cleanup() -> Result<()> {
        let lab = fixture()?;
        let path = lab.results.join("native-import-recovery.log");
        fs::write(&path, b"historical OCI import evidence")?;
        let sha = state::hash_file(&path)?;
        destroy(&lab)?;
        destroy(&lab)?;
        assert_eq!(state::hash_file(&path)?, sha);
        assert!(
            !lab.results
                .join("native-retired/123-1-1/native-import-recovery.log")
                .exists()
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn completed_cleanup_allows_fresh_generation_without_losing_old_archive() -> Result<()> {
        let lab = fixture()?;
        destroy(&lab)?;
        prepare_next(&lab)?;
        prepare_next(&lab)?;
        assert!(!lab.results.join("native-cleanup-complete.json").exists());
        assert!(!lab.results.join("native-destroy-intent.json").exists());
        assert!(
            lab.results
                .join("native-retired/123-1-1/cleanup-complete.json")
                .is_file()
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn archive_collision_and_missing_reserved_source_block_native_deletion() -> Result<()> {
        for collision in [true, false] {
            let lab = fixture()?;
            if collision {
                let target = lab.results.join("native-retired/123-1-1");
                fs::create_dir_all(&target)?;
                fs::write(target.join("foreign"), b"keep")?;
            } else {
                fs::remove_file(lab.results.join("native-control-case"))?;
            }
            assert!(destroy(&lab).is_err());
            let calls = fs::read_to_string(lab.root.join("calls"))?;
            assert!(!calls.contains("container rm"));
            assert!(!calls.contains("volume rm"));
            assert!(
                lab.results
                    .join("native-state/cases/100/producer.jsonl")
                    .exists()
            );
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn cleanup_receipts_bind_daemon_and_root_before_native_calls() -> Result<()> {
        let lab = fixture()?;
        let path = lab.results.join("native-teardown-intent.json");
        let mut value: Value = state::read_json(&path)?;
        value["endpoint"] = "unix:///another-daemon.sock".into();
        state::replace_file(&path, &serde_json::to_vec(&value)?)?;
        let count = fs::read_to_string(lab.root.join("calls"))?.lines().count();
        assert!(down(&lab).is_err());
        assert_eq!(
            fs::read_to_string(lab.root.join("calls"))?.lines().count(),
            count
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}

#[cfg(test)]
mod resource_controls {
    use super::*;
    fn change_owner(lab: &Lab, field: &str, value: Value) -> Result<()> {
        let path = lab.results.join("native-owner.json");
        let mut owner: Value = state::read_json(&path)?;
        owner[field] = value;
        state::replace_file(&path, &serde_json::to_vec(&owner)?)?;
        let path = lab.results.join("native-teardown-intent.json");
        let mut intent: Value = state::read_json(&path)?;
        intent["owner"] = owner;
        state::replace_file(&path, &serde_json::to_vec(&intent)?)?;
        Ok(())
    }
    #[test]
    fn replacement_volume_and_foreign_holder_are_preserved() -> Result<()> {
        for replacement in [true, false] {
            let lab = super::tests::fixture()?;
            let old = json!({"Name":"original-volume","Driver":"local","CreatedAt":"original","Mountpoint":"/var/lib/docker/volumes/original-volume/_data","Labels":null,"Options":null});
            change_owner(&lab, "volumes", json!({"original-volume":old}))?;
            fs::write(lab.root.join("volumes"), b"original-volume\n")?;
            let mut actual = old.clone();
            if replacement {
                actual["CreatedAt"] = "replacement".into();
            } else {
                fs::write(lab.root.join("holders"), format!("{}\n", "c".repeat(64)))?;
            }
            fs::write(
                lab.root.join("volume-original-volume.json"),
                serde_json::to_vec(&json!([actual]))?,
            )?;
            assert!(destroy(&lab).is_err());
            assert!(!lab.root.join("removed-volumes").exists());
            assert!(
                lab.results
                    .join("native-state/cases/100/producer.jsonl")
                    .exists()
            );
            if !replacement {
                fs::write(lab.root.join("holders"), b"")?;
                destroy(&lab)?;
                assert!(lab.results.join("native-cleanup-complete.json").exists());
            }
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn deletion_error_after_all_nodes_disappear_is_resumable_without_adoption() -> Result<()> {
        let lab = super::tests::fixture()?;
        let name = lab.workers[0].clone();
        let id = "a".repeat(64);
        let native = json!({"Id":id,"Name":format!("/{name}"),"Image":"sha256:original","Config":{"Labels":{"io.x-k8s.kind.cluster":lab.cluster}},"Mounts":[],"NetworkSettings":{"Ports":{}}});
        change_owner(
            &lab,
            "nodes",
            json!({name.clone():crate::cluster::node_identity(&native)}),
        )?;
        fs::write(
            lab.root.join("nodes"),
            format!(
                "{}\n",
                json!({"ID":id,"Names":name,"Labels":format!("io.x-k8s.kind.cluster={}",lab.cluster)})
            ),
        )?;
        fs::write(
            lab.root.join(format!("node-{id}.json")),
            serde_json::to_vec(&json!([native]))?,
        )?;
        fs::write(lab.root.join("fail-node-removal"), b"once")?;
        assert!(destroy(&lab).is_err());
        assert!(lab.results.join("native-destroy-intent.json").exists());
        assert_eq!(fs::read_to_string(lab.root.join("nodes"))?, "");
        destroy(&lab)?;
        assert!(lab.results.join("native-cleanup-complete.json").exists());
        assert_eq!(
            fs::read_to_string(lab.root.join("removed-nodes"))?
                .lines()
                .count(),
            1
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}

fn remove_empty_directories(path: &Path) -> Result<()> {
    state::real_tree(path, false)?;
    for entry in fs::read_dir(path)? {
        let child = entry?.path();
        if !fs::symlink_metadata(&child)?.is_dir() {
            return Err("Unexpected entry after evidence archival".into());
        }
        remove_empty_directories(&child)?;
    }
    fs::remove_dir(path)?;
    Ok(())
}

fn active_subset(path: &Path, expected: &Value) -> Result<Value> {
    let actual = state::evidence_tree(path)?;
    let expected = expected.as_object().ok_or("Reserved directory entries")?;
    if !actual
        .as_object()
        .ok_or("Remaining evidence")?
        .iter()
        .all(|(name, value)| expected.get(name) == Some(value))
    {
        return Err("Active evidence changed after archive reservation".into());
    }
    Ok(actual)
}

#[cfg(test)]
mod archive_controls {
    use super::*;
    fn reserve(lab: &Lab) -> Result<Value> {
        down(lab)?;
        let owner = lab.owner(false)?;
        let old: Value = state::read_json(&lab.results.join("native-teardown-intent.json"))?;
        let intent = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"owner":owner,"proof":old["proof"],"entries":source_entries(lab)?,"kubeconfig_sha256":state::hash_file(&lab.kubeconfig())?});
        state::write_json_once(&lab.results.join("native-destroy-intent.json"), &intent)?;
        Ok(intent)
    }
    #[test]
    fn late_readback_replacement_or_removal_blocks_destroy_before_native_actions() -> Result<()> {
        for remove in [false, true] {
            let lab = super::tests::fixture()?;
            let case = lab.results.join("native-state/cases/100");
            let initial = fs::read(case.join("verify-1.json"))?;
            let latest = case.join("verify-2.json");
            fs::write(&latest, &initial)?;
            let receipt = lab.results.join("native-teardown-intent.json");
            let mut intent: Value = state::read_json(&receipt)?;
            intent["proof"] = json!(history::proof(&lab.results)?);
            fs::write(receipt, serde_json::to_vec(&intent)?)?;
            down(&lab)?;

            if remove {
                fs::remove_file(&latest)?;
            } else {
                fs::write(&latest, [initial.as_slice(), b"\n"].concat())?;
            }
            // The initial source seal still validates; the separate teardown
            // receipt must protect the later capture made by full readback.
            history::validate_case(&case)?;
            let before = fs::read(lab.root.join("calls"))?;
            assert!(
                destroy(&lab)
                    .unwrap_err()
                    .to_string()
                    .contains("verification captures changed")
            );
            assert_eq!(fs::read(lab.root.join("calls"))?, before);
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn private_archive_resumes_creation_copy_and_missing_active_copy_cutpoints() -> Result<()> {
        for cut in 0..3 {
            let lab = super::tests::fixture()?;
            let intent = reserve(&lab)?;
            let target = archive_path(&lab, &intent)?;
            if cut == 0 {
                fs::create_dir_all(target.parent().ok_or("archive parent")?)?;
                fs::DirBuilder::new().mode(0o700).create(&target)?;
            } else {
                archive(&lab, &intent)?;
                if cut == 1 {
                    state::remove(&lab.results.join("native-state/cases/100/producer.jsonl"))?;
                } else {
                    fs::remove_dir_all(lab.results.join("native-state"))?;
                }
            }
            destroy(&lab)?;
            assert!(target.join("cleanup-complete.json").exists());
            history::validate_case(&target.join("native-state/cases/100"))?;
            fs::remove_dir_all(lab.root)?;
        }
        Ok(())
    }
    #[test]
    fn new_or_changed_active_evidence_blocks_before_any_node_deletion() -> Result<()> {
        let lab = super::tests::fixture()?;
        let intent = reserve(&lab)?;
        archive(&lab, &intent)?;
        fs::create_dir(lab.results.join("native-state/.build"))?;
        fs::write(lab.results.join("native-state/.build/foreign"), b"preserve")?;
        let before = fs::read_to_string(lab.root.join("calls"))?;
        assert!(destroy(&lab).is_err());
        let after = fs::read_to_string(lab.root.join("calls"))?;
        assert_eq!(before, after);
        assert_eq!(
            fs::read(lab.results.join("native-state/.build/foreign"))?,
            b"preserve"
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
    #[test]
    fn interrupted_active_evidence_removal_resumes_after_published_completion() -> Result<()> {
        let lab = super::tests::fixture()?;
        let intent = reserve(&lab)?;
        let target = archive(&lab, &intent)?;
        let value = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":intent["generation"],"passed":true,"archive":target,"proof":intent["proof"],"reservation":intent});
        state::write_json_once(&target.join("cleanup-complete.json"), &value)?;
        state::write_json_once(&lab.results.join("native-cleanup-complete.json"), &value)?;
        state::remove(&lab.kubeconfig())?;
        state::remove(&lab.results.join("native-state/cases/100/producer.jsonl"))?;
        destroy(&lab)?;
        destroy(&lab)?;
        assert!(!lab.results.join("native-state").exists());
        assert!(
            target
                .join("native-state/cases/100/producer.jsonl")
                .exists()
        );
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}
