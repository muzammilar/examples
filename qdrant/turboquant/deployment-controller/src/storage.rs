//! Fenced disk loss and native empty-peer snapshot repair.
use crate::{
    NativeResult,
    oracles::{Policy, collections, ready},
    records, state,
    transport::{Container, Lab, PROJECT, identifier},
    workflow::wait,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
const VOLUME_FORMAT: &str = r#"{"Name":{{json .Name}},"Labels":{"com.docker.compose.project":{{json (index .Labels "com.docker.compose.project")}},"com.docker.compose.volume":{{json (index .Labels "com.docker.compose.volume")}}},"CreatedAt":{{json .CreatedAt}},"Mountpoint":{{json .Mountpoint}},"Driver":{{json .Driver}},"Scope":{{json .Scope}},"NoOptions":{{not (index . "Options")}}}"#;
fn volume(lab: &Lab, name: &str) -> NativeResult<Value> {
    if name != format!("{PROJECT}_q2") {
        return Err("Unexpected owned disk name".into());
    }
    let row: Value = serde_json::from_str(&lab.docker(
        &[
            "volume".into(),
            "inspect".into(),
            "--format".into(),
            VOLUME_FORMAT.into(),
            name.into(),
        ],
        30,
    )?)?;
    if row["Name"] != name
        || row["Labels"]["com.docker.compose.project"] != PROJECT
        || row["Labels"]["com.docker.compose.volume"] != "q2"
        || !row["CreatedAt"].as_str().is_some_and(|s| !s.is_empty())
        || row["Driver"] != "local"
        || row["Scope"] != "local"
        || row["NoOptions"] != true
    {
        return Err("Foreign or unversioned disk".into());
    }
    Ok(row)
}
fn volume_exists(lab: &Lab, name: &str) -> NativeResult<bool> {
    let names = lab.docker(&["volume".into(), "ls".into(), "-q".into()], 30)?;
    Ok(named_volume_present(&names, name))
}
fn named_volume_present(names: &str, name: &str) -> bool {
    names.lines().any(|value| value == name)
}
pub(crate) fn loss_marker(
    lab: &Lab,
    case: &str,
    peer: u64,
    victim: &Container,
) -> NativeResult<Value> {
    if victim.service != "q2" || victim.running {
        return Err("Disk loss requires the fenced q2 incarnation".into());
    }
    let mounts = victim.mounts.as_array().ok_or("Missing victim mounts")?;
    let mounts: Vec<_> = mounts
        .iter()
        .filter(|row| row["Type"] == "volume" && row["Destination"] == "/qdrant/storage")
        .collect();
    if mounts.len() != 1 {
        return Err("Expected one owned Qdrant storage volume".into());
    }
    let name = mounts[0]["Name"]
        .as_str()
        .ok_or("Missing storage volume name")?;
    let disk = volume(lab, name)?;
    if mounts[0]["Source"] != disk["Mountpoint"] || mounts[0]["RW"] != true {
        return Err("Victim does not mount the proved owned storage volume".into());
    }
    let marker = json!({"version":2,"case":case,"root":lab.root,"project":PROJECT,"endpoint":lab.endpoint(),"deployment_sha256":lab.deployment_digest(),"target":"q2","old_peer_id":peer,"original":victim,"volume":disk,"volume_removed":false,"factory_token":format!("{:x}",Sha256::digest(state::unique_name()?.as_bytes())),"daemon":lab.daemon(),"source_sha256":env!("QDRANT_CONTROLLER_SOURCE")});
    records::save(&lab.root.join("results/pending-replacement.json"), &marker)?;
    Ok(marker)
}
fn loss_contract(
    marker: &Value,
    root: &Path,
    endpoint: &str,
    daemon: &str,
) -> NativeResult<Container> {
    if marker["version"] != 2
        || marker["root"] != root.to_string_lossy().as_ref()
        || marker["project"] != PROJECT
        || marker["endpoint"] != endpoint
        || marker["target"] != "q2"
        || marker["daemon"] != daemon
        || marker["source_sha256"] != env!("QDRANT_CONTROLLER_SOURCE")
        || !marker["factory_token"].as_str().is_some_and(identifier)
    {
        return Err("Pending disk loss does not belong to this native controller/daemon".into());
    }
    let row: Container = serde_json::from_value(marker["original"].clone())?;
    if row.running
        || row.service != "q2"
        || !identifier(&row.id)
        || !row.image.strip_prefix("sha256:").is_some_and(identifier)
        || marker["old_peer_id"].as_u64().is_none()
    {
        return Err("Invalid original disk incarnation".into());
    }
    let disk = &marker["volume"];
    if disk["Name"] != format!("{PROJECT}_q2")
        || disk["Driver"] != "local"
        || disk["Scope"] != "local"
        || disk["NoOptions"] != true
        || disk["Labels"]["com.docker.compose.project"] != PROJECT
        || disk["Labels"]["com.docker.compose.volume"] != "q2"
        || !disk["CreatedAt"]
            .as_str()
            .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
        || !disk["Mountpoint"]
            .as_str()
            .is_some_and(|p| p.starts_with('/'))
    {
        return Err("Pending marker does not identify the original owned q2 volume".into());
    }
    let mounts = row
        .mounts
        .as_array()
        .ok_or("Missing original storage mounts")?;
    let mounts: Vec<_> = mounts
        .iter()
        .filter(|mount| mount["Destination"] == "/qdrant/storage")
        .collect();
    if mounts.len() != 1
        || mounts[0]["Type"] != "volume"
        || mounts[0]["Name"] != disk["Name"]
        || mounts[0]["Source"] != disk["Mountpoint"]
        || mounts[0]["RW"] != true
    {
        return Err("Pending disk is not the original incarnation's mounted storage".into());
    }
    Ok(row)
}
fn require_loss_marker(lab: &Lab, marker: &Value) -> NativeResult<Container> {
    if marker["deployment_sha256"] != lab.deployment_digest() {
        return Err("Deployment changed after the disk-loss intent".into());
    }
    loss_contract(marker, &lab.root, lab.endpoint(), lab.daemon())
}

fn factory_slot<'a>(
    ids: &'a [&str],
    disk_exists: bool,
    original: &str,
) -> NativeResult<Option<&'a str>> {
    if ids.is_empty() {
        if disk_exists {
            return Err("Unsealed replacement volume without its owned factory container; manual diagnosis required".into());
        }
        Ok(None)
    } else {
        if ids.len() != 1 || ids[0] == original {
            return Err("Ambiguous replacement q2 identity".into());
        }
        Ok(Some(ids[0]))
    }
}
pub(crate) fn remove_disk(lab: &Lab, marker: &Value) -> NativeResult<Value> {
    let original = require_loss_marker(lab, marker)?;
    let name = marker["volume"]["Name"]
        .as_str()
        .ok_or("Missing original volume")?;
    let ids = lab.docker(
        &[
            "ps".into(),
            "-aq".into(),
            "--no-trunc".into(),
            "--filter".into(),
            format!("label=com.docker.compose.project={PROJECT}"),
            "--filter".into(),
            "label=com.docker.compose.service=q2".into(),
        ],
        30,
    )?;
    let ids: Vec<_> = ids.split_whitespace().collect();
    if marker["volume_removed"] == true {
        if ids.len() > 1 || ids.contains(&original.id.as_str()) {
            return Err("Original or ambiguous q2 incarnation reappeared after disk loss".into());
        }
        if let Some(id) = ids.first() {
            admit_replacement(lab, marker, lab.inspect_id(id, Some("q2"))?)?;
        } else if volume_exists(lab, name)? {
            return Err(
                "Unsealed replacement volume exists without its invocation-owned container".into(),
            );
        }
        return Ok(marker.clone());
    }
    if !ids.is_empty() {
        if ids != [original.id.as_str()] {
            return Err("Unexpected q2 replacement before disk removal".into());
        }
        let row = lab.inspect_id(&original.id, Some("q2"))?;
        original.unchanged(&row, true)?;
        if row.running {
            return Err("Original disk owner is not fenced".into());
        }
        lab.bound()?;
        lab.docker(&["rm".into(), original.id], 30)?;
    }
    if volume_exists(lab, name)? {
        if volume(lab, name)? != marker["volume"] {
            return Err("Original volume identity changed before removal".into());
        }
        lab.bound()?;
        lab.docker(&["volume".into(), "rm".into(), name.into()], 30)?;
    }
    if volume_exists(lab, name)? {
        return Err("Original volume still exists after disk removal".into());
    }
    let mut removed = marker.clone();
    removed["volume_removed"] = json!(true);
    records::replace(
        &lab.root.join("results/pending-replacement.json"),
        marker,
        &removed,
    )?;
    Ok(removed)
}
fn factory(lab: &Lab, marker: &Value) -> NativeResult<Container> {
    let original = require_loss_marker(lab, marker)?;
    if marker["volume_removed"] != true {
        return Err("Disk loss is not established".into());
    }
    let token = marker["factory_token"].as_str().unwrap();
    let ids = lab.docker(
        &[
            "ps".into(),
            "-aq".into(),
            "--no-trunc".into(),
            "--filter".into(),
            format!("label=com.docker.compose.project={PROJECT}"),
            "--filter".into(),
            "label=com.docker.compose.service=q2".into(),
        ],
        30,
    )?;
    let ids: Vec<_> = ids.split_whitespace().collect();
    let slot = factory_slot(
        &ids,
        volume_exists(
            lab,
            marker["volume"]["Name"]
                .as_str()
                .ok_or("Missing replacement volume")?,
        )?,
        &original.id,
    )?;
    let row = match slot {
        None => {
            let override_path = lab.root.join(format!(
                "results/{}-factory.json",
                marker["case"].as_str().ok_or("Missing replacement case")?
            ));
            let declaration = json!({"services":{"q2":{"image":original.image,"labels":{"lab.qdrant.replacement":token}}}});
            if records::present(&override_path)? {
                if records::load(&override_path)? != declaration {
                    return Err("Factory declaration changed".into());
                }
            } else {
                records::save(&override_path, &declaration)?;
            }
            lab.bound()?;
            lab.docker(
                &[
                    "compose".into(),
                    "--env-file".into(),
                    "/dev/null".into(),
                    "--project-directory".into(),
                    lab.root.to_string_lossy().into_owned(),
                    "--file".into(),
                    lab.root
                        .join("docker-compose.yml")
                        .to_string_lossy()
                        .into_owned(),
                    "--file".into(),
                    override_path.to_string_lossy().into_owned(),
                    "--project-name".into(),
                    PROJECT.into(),
                    "up".into(),
                    "--no-build".into(),
                    "--pull".into(),
                    "never".into(),
                    "--no-deps".into(),
                    "-d".into(),
                    "q2".into(),
                ],
                120,
            )?;
            lab.service("q2")?
        }
        Some(id) => lab.inspect_id(id, Some("q2"))?,
    };
    admit_replacement(lab, marker, row)
}

fn admit_replacement(lab: &Lab, marker: &Value, row: Container) -> NativeResult<Container> {
    let original = require_loss_marker(lab, marker)?;
    let token = marker["factory_token"].as_str().unwrap();
    // Only the known replacement label is projected, never foreign Env/logs.
    if row.replacement != token
        || row.image != original.image
        || row.id == original.id
        || !row.running
    {
        return Err("Unsealed or changed-image replacement".into());
    }
    let name = marker["volume"]["Name"].as_str().unwrap();
    let current = volume(lab, name)?;
    let mounts = row.mounts.as_array().ok_or("Missing replacement mounts")?;
    let mounts: Vec<_> = mounts
        .iter()
        .filter(|mount| mount["Destination"] == "/qdrant/storage")
        .collect();
    if mounts.len() != 1
        || mounts[0]["Type"] != "volume"
        || mounts[0]["Name"] != name
        || mounts[0]["Source"] != current["Mountpoint"]
        || mounts[0]["RW"] != true
    {
        return Err("Replacement does not mount the proved owned storage volume".into());
    }
    if current["CreatedAt"] == marker["volume"]["CreatedAt"] {
        return Err("Replacement reused the lost disk identity".into());
    }
    Ok(row)
}
pub(crate) fn recover_disk(
    lab: &Lab,
    policy: &Policy,
    pending: &Value,
) -> NativeResult<(Value, u64, u64)> {
    let pending = remove_disk(lab, pending)?;
    let old = pending["old_peer_id"].as_u64().unwrap();
    let source = lab.live_host()?.service;
    let plan = policy.check(lab, "drop-plan", &json!({"old":old,"graph":lab.api(&source,"GET","/cluster",&Value::Null)?,"collections":collections(lab,&source)?}))?;
    for action in plan["actions"]
        .as_array()
        .ok_or("Invalid lost-replica plan")?
    {
        lab.api(
            &source,
            "POST",
            &format!(
                "/collections/{}/cluster",
                action["collection"]
                    .as_str()
                    .ok_or("Missing repair collection")?
            ),
            &action["body"],
        )?;
    }
    if plan["remove_peer"] == true {
        lab.api(
            &source,
            "DELETE",
            &format!("/cluster/peer/{old}"),
            &Value::Null,
        )?;
    }
    factory(lab, &pending)?;
    let new = wait(lab, "empty replacement joined Raft", 300, || {
        let value = policy.check(
            lab,
            "joined",
            &json!({"old":old,"graph":lab.api(&source,"GET","/cluster",&Value::Null)?}),
        )?;
        Ok(value.as_u64())
    })?;
    let actions = policy.check(
        lab,
        "replicate-plan",
        &json!({"new":new,"source":collections(lab,&source)?,"target":collections(lab,"q2")?}),
    )?;
    for action in actions
        .as_array()
        .ok_or("Invalid snapshot replication plan")?
    {
        lab.api(
            &source,
            "POST",
            &format!(
                "/collections/{}/cluster",
                action["collection"]
                    .as_str()
                    .ok_or("Missing repair collection")?
            ),
            &action["body"],
        )?;
    }
    ready(lab, policy)?;
    Ok((pending, old, new))
}
pub(crate) fn restore_process(lab: &Lab, victim: &Container) -> NativeResult<()> {
    let row = lab.inspect_id(&victim.id, Some(&victim.service))?;
    victim.unchanged(&row, false)?;
    if !row.running {
        lab.bound()?;
        lab.docker(&["start".into(), row.id], 30)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn loss() -> Value {
        json!({"version":2,"root":"/owned/qdrant","project":PROJECT,"endpoint":"unix:///owned/docker.sock","target":"q2","daemon":"owned-daemon","source_sha256":env!("QDRANT_CONTROLLER_SOURCE"),"factory_token":"a".repeat(64),"old_peer_id":42,"volume":{"Name":format!("{PROJECT}_q2"),"Labels":{"com.docker.compose.project":PROJECT,"com.docker.compose.volume":"q2"},"Driver":"local","Scope":"local","NoOptions":true,"CreatedAt":"2026-12-05T00:00:00Z","Mountpoint":"/var/lib/docker/volumes/q2/_data"},"original":{"id":"b".repeat(64),"image":format!("sha256:{}","c".repeat(64)),"service":"q2","started":"2026-12-05T00:00:00Z","running":false,"exit_code":137,"mounts":[{"Name":format!("{PROJECT}_q2"),"Type":"volume","Destination":"/qdrant/storage","Source":"/var/lib/docker/volumes/q2/_data","RW":true}],"token":"","replacement":""}})
    }
    #[test]
    fn copied_replacement_marker_cannot_authorize_another_checkout() {
        let marker = loss();
        assert!(
            loss_contract(
                &marker,
                Path::new("/owned/qdrant"),
                "unix:///owned/docker.sock",
                "owned-daemon"
            )
            .is_ok()
        );
        for foreign in ["root", "project", "endpoint", "daemon", "source_sha256"] {
            let mut marker = marker.clone();
            marker[foreign] = json!("foreign");
            assert!(
                loss_contract(
                    &marker,
                    Path::new("/owned/qdrant"),
                    "unix:///owned/docker.sock",
                    "owned-daemon"
                )
                .is_err(),
                "{foreign}"
            );
        }
    }
    fn projected_loss(fixture: &crate::projected::Fixture) -> Value {
        let mut marker = loss();
        marker["root"] = json!(fixture.root);
        marker["endpoint"] = json!(fixture.lab.endpoint());
        marker["daemon"] = json!(fixture.lab.daemon());
        marker["deployment_sha256"] = json!(fixture.lab.deployment_digest());
        marker["volume_removed"] = json!(true);
        marker["case"] = json!("disk-control");
        marker
    }
    fn no_mutations(fixture: &crate::projected::Fixture) {
        for call in fixture.state()["calls"].as_array().unwrap() {
            assert!(
                !["compose", "exec", "rm", "kill", "start"].contains(&call[0].as_str().unwrap()),
                "unexpected mutation: {call}"
            );
            assert!(
                !(call[0] == "volume" && call[1] == "rm"),
                "unexpected volume removal: {call}"
            );
        }
    }
    #[test]
    fn actual_factory_does_not_attach_a_foreign_or_unlabelled_collision() {
        let fixture = crate::projected::Fixture::new().unwrap();
        let marker = projected_loss(&fixture);
        let mut state = fixture.state();
        state["volume_names"] = json!([format!("{PROJECT}_q2")]);
        state["volumes"][format!("{PROJECT}_q2")] =
            json!({"Name":format!("{PROJECT}_q2"),"Labels":{}});
        fixture.set(&state);
        let error = factory(&fixture.lab, &marker).unwrap_err().to_string();
        assert!(
            error.contains("Unsealed replacement volume"),
            "{error}; {}",
            fixture.diagnostic()
        );
        no_mutations(&fixture);
        assert!(
            fixture.state()["calls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|args| args[0] == "volume" && args[1] == "ls")
        );
    }
    #[test]
    fn actual_removed_disk_path_refuses_foreign_marker_before_transport() {
        let fixture = crate::projected::Fixture::new().unwrap();
        for field in ["root", "volume"] {
            let mut marker = projected_loss(&fixture);
            if field == "root" {
                marker["root"] = json!("/foreign-root");
            } else {
                marker["volume"]["Name"] = json!("foreign-volume");
            }
            assert!(remove_disk(&fixture.lab, &marker).is_err());
        }
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn stale_original_rejoin_is_refused_before_native_drop_apis() {
        let fixture = crate::projected::Fixture::new().unwrap();
        let marker = projected_loss(&fixture);
        let mut state = fixture.state();
        state["containers"] = json!([fixture.container("q2", &"b".repeat(64))]);
        fixture.set(&state);
        let error = remove_disk(&fixture.lab, &marker).unwrap_err().to_string();
        assert!(
            error.contains("reappeared"),
            "{error}; {}",
            fixture.diagnostic()
        );
        no_mutations(&fixture);
    }
    #[test]
    fn unknown_new_container_is_refused_before_native_drop_apis() {
        let fixture = crate::projected::Fixture::new().unwrap();
        let marker = projected_loss(&fixture);
        let mut row = fixture.container("q2", &"d".repeat(64));
        row["State"]["Running"] = json!(true);
        let mut state = fixture.state();
        state["containers"] = json!([row]);
        fixture.set(&state);
        let error = remove_disk(&fixture.lab, &marker).unwrap_err().to_string();
        assert!(
            error.contains("Unsealed"),
            "{error}; {}",
            fixture.diagnostic()
        );
        no_mutations(&fixture);
    }
    #[test]
    fn an_expected_volume_name_is_not_hidden_by_missing_ownership_labels() {
        // `docker volume ls -q` deliberately has no project-label filter. The
        // factory must not attach a pre-existing unsealed volume at this name.
        let names = "another-project-data\nqdrant-turboquant_q2\n";
        let present = named_volume_present(names, "qdrant-turboquant_q2");
        assert!(present);
        assert!(factory_slot(&[], present, &"b".repeat(64)).is_err());
        assert!(factory_slot(&[], false, &"b".repeat(64)).unwrap().is_none());
    }
    #[test]
    fn original_or_multiple_container_identities_do_not_authorize_factory_reuse() {
        let original = "b".repeat(64);
        let replacement = "d".repeat(64);
        assert!(factory_slot(&[&original], false, &original).is_err());
        assert!(factory_slot(&[&replacement, &original], true, &original).is_err());
        assert_eq!(
            factory_slot(&[&replacement], true, &original).unwrap(),
            Some(replacement.as_str())
        );
    }
}
