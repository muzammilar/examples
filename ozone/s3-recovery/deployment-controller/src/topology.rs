use crate::{Result, deployment::Lab, state};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};
pub fn om_roles(raw: &Value) -> Result<Value> {
    let mut roles = serde_json::Map::new();
    for entry in raw.as_array().ok_or("OM roles array")? {
        for (id, v) in entry.as_object().ok_or("OM role entry")? {
            if !["om1", "om2", "om3"].contains(&id.as_str())
                || roles.insert(id.clone(), v.clone()).is_some()
            {
                return Err("Unknown/duplicate OM membership".into());
            }
        }
    }
    Ok(roles.into())
}
pub fn wait_om(lab: &Lab, dir: &Path, excluded: Option<&str>) -> Result<Value> {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        lab.runner.check()?;
        let raw: Value = serde_json::from_str(&lab.admin(&[
            "admin",
            "om",
            "roles",
            "--service-id",
            "omservice",
            "--json",
        ])?)?;
        let roles = om_roles(&raw)?;
        let members = roles.as_object().ok_or("roles")?;
        let active = members
            .iter()
            .filter(|(k, _)| Some(k.as_str()) != excluded)
            .collect::<Vec<_>>();
        let leaders = active
            .iter()
            .filter(|(_, v)| v["serverRole"] == "LEADER")
            .collect::<Vec<_>>();
        if leaders.len() == 1
            && active.len() == if excluded.is_some() { 2 } else { 3 }
            && active
                .iter()
                .all(|(_, v)| v["serverRole"] == "LEADER" || v["serverRole"] == "FOLLOWER")
        {
            let v = json!({"leader":leaders[0].0,"roles":roles,"at_ns":state::now()?});
            state::write_json_once(&dir.join(format!("om-roles-{}.json", state::now()?)), &v)?;
            return Ok(v);
        }
        if Instant::now() >= until {
            return Err("Native OM membership did not converge".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
pub fn closed(info: &Value, nodes: &Value) -> Result<Value> {
    let mut node_ids = BTreeSet::new();
    for node in nodes.as_array().ok_or("DataNode list")? {
        let id = node["id"].as_str().ok_or("DataNode ID")?;
        if !node_ids.insert(id) {
            return Err("Duplicate native DataNode identity".into());
        }
    }
    let healthy = nodes
        .as_array()
        .ok_or("DataNode list")?
        .iter()
        .filter(|n| n["healthState"] == "HEALTHY" && n["opState"] == "IN_SERVICE")
        .map(|n| n["id"].as_str().ok_or("DN ID"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let mut replicas = BTreeMap::new();
    for r in info["replicas"].as_array().ok_or("replicas")? {
        let id = r["datanodeDetails"]["id"]["uuid"]
            .as_str()
            .ok_or("replica ID")?;
        if healthy.contains(id) && r["state"] == "CLOSED" && replicas.insert(id, r).is_some() {
            return Err("Duplicate native replica identity".into());
        }
    }
    let seq = replicas
        .values()
        .map(|r| r["sequenceId"].as_u64().ok_or("replica sequence"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let bytes = replicas
        .values()
        .map(|r| r["bytesUsed"].as_u64().ok_or("replica bytes"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let count = replicas
        .values()
        .map(|r| r["keyCount"].as_u64().ok_or("replica blocks"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    Ok(
        json!({"stable":info["containerInfo"]["state"]=="CLOSED"&&replicas.len()==3&&seq.len()==1&&bytes.len()==1&&count.len()==1,"container_id":info["containerInfo"]["containerID"],"healthy_closed_ids":replicas.keys().collect::<Vec<_>>(),"sequences":seq,"bytes_per_copy":bytes,"blocks_per_copy":count,"scope":"Native per-copy reported state/sequence/size plus independent logical S3 body oracle, not independent per-copy byte hashing"}),
    )
}
pub fn container(lab: &Lab, id: u64) -> Result<Value> {
    Ok(serde_json::from_str(&lab.admin(&[
        "admin",
        "container",
        "info",
        &id.to_string(),
        "--json",
    ])?)?)
}
pub fn wait_closed(lab: &Lab, dir: &Path, id: u64, excluded: Option<&str>) -> Result<Value> {
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        lab.runner.check()?;
        let info = container(lab, id)?;
        let nodes: Value =
            serde_json::from_str(&lab.admin(&["admin", "datanode", "list", "--json"])?)?;
        let mut proof = closed(&info, &nodes)?;
        state::write_json_once(
            &dir.join(format!("container-observation-{}.json", state::now()?)),
            &json!({"container":info,"nodes":nodes,"summary":proof}),
        )?;
        let valid = if let Some(id) = excluded {
            !proof["healthy_closed_ids"]
                .as_array()
                .ok_or("copies")?
                .iter()
                .any(|v| v == id)
                && nodes
                    .as_array()
                    .ok_or("nodes")?
                    .iter()
                    .any(|n| n["id"] == id && n["healthState"] == "DEAD")
        } else {
            nodes
                .as_array()
                .ok_or("nodes")?
                .iter()
                .filter(|n| n["healthState"] == "HEALTHY" && n["opState"] == "IN_SERVICE")
                .count()
                == 4
        };
        if proof["stable"] == true && valid {
            proof["at_ns"] = serde_json::to_value(state::now()?)?;
            return Ok(proof);
        }
        if Instant::now() >= until {
            return Err("Three native healthy closed copies did not converge".into());
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}
pub fn protected(lab: &Lab) -> Result<(u64, Value)> {
    let control = std::fs::read_to_string(lab.results.join("native-control-case"))?;
    let key = format!(
        "/s3v/ozone-lab/cases/{}/object-0000000000000000",
        control.trim()
    );
    let details: Value = serde_json::from_str(&lab.admin(&["sh", "key", "info", &key])?)?;
    let id = details["ozoneKeyLocations"][0]["containerID"]
        .as_u64()
        .ok_or("protected container")?;
    if container(lab, id)?["containerInfo"]["state"] != "CLOSED" {
        lab.admin(&["admin", "container", "close", &id.to_string()])?;
    }
    Ok((
        id,
        wait_closed(
            lab,
            &lab.results.join("native-state/cases").join(control.trim()),
            id,
            None,
        )?,
    ))
}
pub fn choose_dn(lab: &Lab, run: &str, id: u64, before: &Value) -> Result<(String, String, Value)> {
    let key = format!("/s3v/ozone-lab/cases/{run}/object-0000000000000000");
    let details: Value = serde_json::from_str(&lab.admin(&["sh", "key", "info", &key])?)?;
    let live = details["ozoneKeyLocations"][0]["containerID"]
        .as_u64()
        .ok_or("live container")?;
    let info = container(lab, live)?;
    let active = info["pipeline"]["nodesInOrder"]
        .as_array()
        .ok_or("pipeline")?
        .iter()
        .map(|x| x["id"]["uuid"].as_str().ok_or("pipeline ID"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let target = before["healthy_closed_ids"]
        .as_array()
        .ok_or("protected replicas")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| active.contains(id))
        .min()
        .ok_or("No protected holder in active pipeline")?;
    let nodes: Value = serde_json::from_str(&lab.admin(&["admin", "datanode", "list", "--json"])?)?;
    let node = nodes
        .as_array()
        .ok_or("nodes")?
        .iter()
        .find(|n| n["id"] == target)
        .ok_or("target DN")?;
    let owner = lab.owner(false)?;
    for role in ["dn1", "dn2", "dn3", "dn4"] {
        let cid = owner["inventory"]["containers"][role]["Id"]
            .as_str()
            .ok_or("owned DN")?;
        let v = lab.inspect("container", cid)?;
        if v["NetworkSettings"]["Networks"][format!("{}_lab", lab.project)]["IPAddress"]
            == node["ipAddress"]
        {
            return Ok((
                role.into(),
                target.into(),
                json!({"protected_container":id,"live_container":live,"target_uuid":target,"target_ip":node["ipAddress"],"initial_copies":before}),
            ));
        }
    }
    Err("Native DN did not map to an owned member".into())
}
pub fn replica_summary(doc: &Value, expected: &BTreeSet<String>) -> Result<Value> {
    let keys = doc["keys"].as_array().ok_or("Native verifier keys")?;
    let mut names = BTreeSet::new();
    let mut failed = BTreeSet::new();
    for key in keys {
        let name = key["name"].as_str().ok_or("native key name")?;
        if !names.insert(name.to_owned()) {
            return Err("Duplicate native verified key".into());
        }
        let blocks = key["blocks"].as_array().ok_or("native blocks")?;
        if key["pass"] != true || blocks.is_empty() {
            failed.insert(name.to_owned());
        }
        for block in blocks {
            let replicas = block["replicas"].as_array().ok_or("block replicas")?;
            let ids = replicas
                .iter()
                .map(|r| r["datanode"]["uuid"].as_str().ok_or("replica UUID"))
                .collect::<std::result::Result<BTreeSet<_>, _>>()?;
            if replicas.len() != 3 || ids.len() != 3 {
                failed.insert(name.to_owned());
            }
            for r in replicas {
                let checks = r["checks"].as_array().ok_or("replica checks")?;
                let types = checks
                    .iter()
                    .map(|c| c["type"].as_str().ok_or("check type"))
                    .collect::<std::result::Result<BTreeSet<_>, _>>()?;
                if checks.len() != 3
                    || types != BTreeSet::from(["checksum", "blockExistence", "containerState"])
                    || checks
                        .iter()
                        .any(|c| c["completed"] != true || c["pass"] != true)
                {
                    failed.insert(name.to_owned());
                }
            }
        }
    }
    Ok(
        json!({"passed":doc["pass"]==true&&failed.is_empty()&&names==*expected,"keys_checked":keys.len(),"keys_failed":failed.len(),"failed_key_sample":failed.iter().take(5).collect::<Vec<_>>(),"expected_keys":expected.len(),"scope":"Exactly three distinct native replicas and one of each checksum/block-existence/container-state check; separate logical-body oracle"}),
    )
}
pub fn replica_check(lab: &Lab) -> Result<()> {
    let visible: Value = serde_json::from_str(&lab.admin(&[
        "sh",
        "key",
        "list",
        "--length",
        "10000",
        "/s3v/ozone-lab",
    ])?)?;
    let bucket: Value =
        serde_json::from_str(&lab.admin(&["sh", "bucket", "info", "/s3v/ozone-lab"])?)?;
    let expected = visible
        .as_array()
        .ok_or("key inventory")?
        .iter()
        .map(|k| k["name"].as_str().map(str::to_owned).ok_or("key name"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    if expected.len() as u64 != bucket["usedNamespace"].as_u64().ok_or("namespace size")? {
        return Err("Incomplete native namespace inventory".into());
    }
    let raw: Value = serde_json::from_str(&lab.admin(&[
        "debug",
        "replicas",
        "verify",
        "--all-results",
        "--checksums",
        "--block-existence",
        "--container-state",
        "--container-cache-size",
        "64",
        "--type",
        "RATIS",
        "--replication",
        "THREE",
        "--service-id",
        "scmservice",
        "o3://omservice/s3v/ozone-lab",
    ])?)?;
    let id = state::now()?;
    state::write_json_once(
        &lab.results.join(format!("native-replicas-{id}.json")),
        &raw,
    )?;
    let summary = replica_summary(&raw, &expected)?;
    state::write_json_once(
        &lab.results
            .join(format!("native-replica-summary-{id}.json")),
        &summary,
    )?;
    if summary["passed"] != true {
        return Err(
            "Native replica JSON failed despite process success; evidence preserved".into(),
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_fourth_replica_rejected() -> Result<()> {
        let checks = json!([{"type":"checksum","pass":true,"completed":true},{"type":"blockExistence","pass":true,"completed":true},{"type":"containerState","pass":true,"completed":true}]);
        let reps = ["a", "b", "c", "a"].map(|id| json!({"datanode":{"uuid":id},"checks":checks}));
        let d = json!({"pass":true,"keys":[{"name":"k","pass":true,"blocks":[{"replicas":reps}]}]});
        assert_eq!(
            replica_summary(&d, &BTreeSet::from(["k".into()]))?["passed"],
            false
        );
        Ok(())
    }
}

#[cfg(test)]
mod original_controls {
    use super::*;
    #[test]
    fn dead_or_stale_third_copy_never_restores_redundancy() -> Result<()> {
        let mut nodes = json!([{"id":"a","healthState":"HEALTHY","opState":"IN_SERVICE"},{"id":"b","healthState":"HEALTHY","opState":"IN_SERVICE"},{"id":"c","healthState":"HEALTHY","opState":"IN_SERVICE"}]);
        let replicas=["a","b","c"].map(|id|json!({"datanodeDetails":{"id":{"uuid":id}},"state":"CLOSED","sequenceId":17,"bytesUsed":1234,"keyCount":2}));
        let mut info =
            json!({"containerInfo":{"state":"CLOSED","containerID":2},"replicas":replicas});
        assert_eq!(closed(&info, &nodes)?["stable"], true);
        nodes[2]["healthState"] = "DEAD".into();
        assert_eq!(closed(&info, &nodes)?["stable"], false);
        nodes[2]["healthState"] = "HEALTHY".into();
        info["replicas"][2]["sequenceId"] = 16.into();
        assert_eq!(closed(&info, &nodes)?["stable"], false);
        Ok(())
    }
    #[test]
    fn failed_native_json_cannot_be_overridden_by_exit_success() -> Result<()> {
        assert_eq!(
            replica_summary(&json!({"pass":false,"keys":[]}), &BTreeSet::new())?["passed"],
            false
        );
        Ok(())
    }
    #[test]
    fn duplicate_om_id_is_rejected() -> Result<()> {
        assert!(
            om_roles(&json!([{"om1":{"serverRole":"LEADER"}},{"om1":{"serverRole":"FOLLOWER"}}]))
                .is_err()
        );
        Ok(())
    }
}
