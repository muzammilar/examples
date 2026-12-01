//! Admission only: the host still collects observations and performs every fault.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn text<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value[name]
        .as_str()
        .ok_or_else(|| invalid(format!("Missing or invalid {name}")))
}
fn array<'a>(value: &'a Value, name: &str) -> io::Result<&'a [Value]> {
    value[name]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("Missing or invalid {name}")))
}
fn unique_rows(rows: &[Value], id: &str, address: &str) -> io::Result<()> {
    let mut ids = BTreeSet::new();
    let mut addresses = BTreeSet::new();
    for row in rows {
        let key = text(row, id)?;
        let host = text(row, address)?;
        if key.is_empty() || host.is_empty() || !ids.insert(key) || !addresses.insert(host) {
            return Err(invalid("Duplicate or empty native member identity"));
        }
    }
    Ok(())
}
fn membership(request: &Value) -> io::Result<Value> {
    let count = request["count"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("Invalid backend count"))?;
    let front = array(request, "frontends")?;
    let back = array(request, "backends")?;
    unique_rows(front, "Id", "IP")?;
    unique_rows(back, "BackendId", "IP")?;
    let mut leaders = 0;
    let mut alive = true;
    for row in front {
        alive &= text(row, "Alive")? == "true";
        leaders += usize::from(text(row, "Role")? == "LEADER");
    }
    for row in back {
        alive &= text(row, "Alive")? == "true";
    }
    Ok(json!(
        front.len() == 3 && back.len() as u64 == count && leaders == 1 && alive
    ))
}
fn settings(request: &Value) -> io::Result<Value> {
    let count = request["count"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("Invalid backend count"))?;
    let rows = array(request, "settings")?;
    let mut ids = BTreeSet::new();
    let mut ready = true;
    for row in rows {
        let id = text(row, "BE_ID")?;
        if id.is_empty() || !ids.insert(id) || text(row, "NAME")? != "sync_tablet_meta" {
            return Err(invalid("Duplicate or unrelated backend setting"));
        }
        ready &= text(row, "VALUE")? == "true";
    }
    Ok(json!(rows.len() as u64 == count && ready))
}
fn pod_map(rows: &[Value]) -> io::Result<BTreeMap<&str, &Value>> {
    let mut result = BTreeMap::new();
    for row in rows {
        let name = text(&row["metadata"], "name")?;
        if name.is_empty() || result.insert(name, row).is_some() {
            return Err(invalid("Duplicate or empty Pod name"));
        }
    }
    Ok(result)
}
fn container_ids(pod: &Value) -> io::Result<Vec<&str>> {
    let mut ids = Vec::new();
    let mut unique = BTreeSet::new();
    for row in array(&pod["status"], "containerStatuses")? {
        let id = text(row, "containerID")?;
        if id.is_empty() || !unique.insert(id) {
            return Err(invalid("Missing or duplicate survivor container identity"));
        }
        ids.push(id);
    }
    if ids.is_empty() {
        return Err(invalid("Missing survivor container identities"));
    }
    Ok(ids)
}
fn placement(request: &Value) -> io::Result<Value> {
    let pods = pod_map(array(request, "pods")?)?;
    // Placement is the initial three-member gate, not scale-out admission.
    let workers: BTreeSet<_> = [
        "starrocks-operator-worker",
        "starrocks-operator-worker2",
        "starrocks-operator-worker3",
    ]
    .into_iter()
    .collect();
    for role in ["fe", "be"] {
        let prefix = format!("orders-{role}-");
        let expected: BTreeSet<_> = (0..3).map(|n| format!("{prefix}{n}")).collect();
        let members: Vec<_> = pods
            .iter()
            .filter(|(name, _)| name.starts_with(&prefix))
            .collect();
        let mut nodes = BTreeSet::new();
        for (_, pod) in &members {
            let node = text(&pod["spec"], "nodeName")?;
            if node.is_empty() {
                return Err(invalid("Database Pod has no assigned worker"));
            }
            nodes.insert(node);
        }
        let names: BTreeSet<_> = members
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect();
        if names != expected || nodes != workers {
            return Err(invalid(format!(
                "expected one {role} per worker before loading data"
            )));
        }
    }
    Ok(json!(true))
}
fn survivors(request: &Value) -> io::Result<Value> {
    let mode = text(request, "case_mode")?;
    if ![
        "scale-out",
        "scale-in",
        "scale-up",
        "scale-down",
        "rolling-restart",
        "failover",
        "chaos-fe-leader",
        "chaos-node",
        "chaos-operator",
        "disk-failure",
        "chaos-network",
        "chaos-write-quorum",
        "drain-test",
    ]
    .contains(&mode)
    {
        return Err(invalid("Unknown survivor operation"));
    }
    let before = pod_map(array(request, "before")?)?;
    let current = pod_map(array(request, "after")?)?;
    let details = &request["details"];
    let mut checked = serde_json::Map::new();
    for (name, old) in before {
        if !name.starts_with("orders-fe-") && !name.starts_with("orders-be-") {
            continue;
        }
        if ([
            "scale-up",
            "scale-down",
            "rolling-restart",
            "chaos-operator",
        ]
        .contains(&mode)
            && name.starts_with("orders-be-"))
            || (mode == "scale-in" && ["orders-be-3", "orders-be-4"].contains(&name))
            || (mode == "chaos-write-quorum" && ["orders-be-1", "orders-be-2"].contains(&name))
        {
            continue;
        }
        if ["chaos-node", "drain-test"].contains(&mode)
            && text(&old["spec"], "nodeName")? == text(details, "target_node")?
        {
            continue;
        }
        if ["failover", "chaos-fe-leader", "disk-failure"].contains(&mode)
            && name == text(details, "target_pod")?
        {
            continue;
        }
        let uid = text(&old["metadata"], "uid")?;
        let ids = container_ids(old)?;
        if uid.is_empty() {
            return Err(invalid("Missing survivor Pod UID"));
        }
        let new = current
            .get(name)
            .ok_or_else(|| invalid(format!("unrelated database member restarted: {name}")))?;
        if text(&new["metadata"], "uid")? != uid || container_ids(new)? != ids {
            return Err(invalid(format!(
                "unrelated database member restarted: {name}"
            )));
        }
        checked.insert(name.into(), json!({"pod_uid":uid,"container_ids":ids}));
    }
    if checked.is_empty() {
        return Err(invalid("No unaffected database survivors"));
    }
    Ok(Value::Object(checked))
}

pub fn check(request: &Value) -> io::Result<Value> {
    match text(request, "mode")? {
        "membership" => membership(request),
        "settings" => settings(request),
        "placement" => placement(request),
        "survivors" => survivors(request),
        _ => Err(invalid("Unknown operation evidence mode")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_counts_leader_and_unique_native_members() {
        let front: Vec<_> = (0..3).map(|n| json!({"Id":n.to_string(),"IP":format!("fe-{n}"),"Alive":"true","Role":if n==0 {"LEADER"} else {"FOLLOWER"}})).collect();
        let back: Vec<_> = (0..3)
            .map(|n| json!({"BackendId":n.to_string(),"IP":format!("be-{n}"),"Alive":"true"}))
            .collect();
        let mut request = json!({"mode":"membership","count":3,"frontends":front,"backends":back});
        assert_eq!(check(&request).unwrap(), true);
        request["backends"][0]["Alive"] = json!("false");
        assert_eq!(check(&request).unwrap(), false);
        request["backends"][0]["Alive"] = json!("true");
        request["frontends"][2] = request["frontends"][1].clone();
        assert!(check(&request).is_err());
    }

    #[test]
    fn backend_settings_cannot_repeat_one_backend() {
        let mut request = json!({"mode":"settings","count":2,"settings":[
            {"BE_ID":"10001","NAME":"sync_tablet_meta","VALUE":"true"},
            {"BE_ID":"10002","NAME":"sync_tablet_meta","VALUE":"false"}]});
        assert_eq!(check(&request).unwrap(), false);
        request["settings"][1]["VALUE"] = json!("true");
        assert_eq!(check(&request).unwrap(), true);
        request["settings"][1]["BE_ID"] = json!("10001");
        assert!(check(&request).is_err());
    }

    #[test]
    fn missing_and_wrongly_typed_observations_fail_closed() {
        assert!(check(&json!({"mode":"membership","count":true})).is_err());
        assert!(check(&json!({"mode":"placement","pods":[]})).is_err());
        assert!(check(&json!({"mode":"survivors","case_mode":"unknown","before":[],"after":[],"details":{}})).is_err());
        assert!(check(&json!({"mode":"survivors","case_mode":"scale-out","before":[],"after":[],"details":{}})).is_err());
    }
}
