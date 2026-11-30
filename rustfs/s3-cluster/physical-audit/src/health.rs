//! Interpret the pinned RustFS native health, replacement and heal receipts.

use super::{Result, require};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const NODES: [&str; 4] = ["rustfs0", "rustfs1", "rustfs2", "rustfs3"];

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| format!("missing native field {key}").into())
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    field(value, key)?
        .as_str()
        .ok_or_else(|| format!("invalid native string {key}").into())
}

fn flag(value: &Value, key: &str) -> Result<bool> {
    field(value, key)?
        .as_bool()
        .ok_or_else(|| format!("invalid native Boolean {key}").into())
}

fn number(value: &Value, key: &str) -> Result<u64> {
    field(value, key)?
        .as_u64()
        .ok_or_else(|| format!("invalid native counter {key}").into())
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    field(value, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("invalid native array {key}").into())
}

fn native_uuid(value: &str) -> Result<&str> {
    let parsed = Uuid::parse_str(value).map_err(|_| "noncanonical native UUID")?;
    require(
        parsed.hyphenated().to_string() == value,
        "noncanonical native UUID",
    )?;
    Ok(value)
}

fn inspect_member(view: &Value, repaired: bool) -> Result<Option<Value>> {
    require(
        text(view, "bitrotSelftest")? == "passed",
        "native bitrot self-test is not verified",
    )?;
    let ready = field(view, "ready")?;
    if !flag(ready, "ready")? {
        return Ok(None);
    }
    let details = field(ready, "details")?;
    for area in ["storage", "lock", "iam", "poolMetadata"] {
        if !flag(field(details, area)?, "ready")? {
            return Ok(None);
        }
    }
    let storage = field(details, "storage")?;
    if !flag(storage, "readQuorum")? || !flag(storage, "writeQuorum")? {
        return Ok(None);
    }

    let info = field(view, "info")?;
    let backend = field(info, "backend")?;
    require(
        text(backend, "backendType")? == "Erasure"
            && array(backend, "totalSets")? == [json!(1)]
            && array(backend, "totalDrivesPerSet")? == [json!(4)]
            && number(backend, "standardSCParity")? == 2,
        "native erasure layout differs from EC2+2 / one four-drive set",
    )?;
    if number(backend, "onlineDisks")? != 4
        || number(backend, "offlineDisks")? != 0
        || number(backend, "unknownDisks")? != 0
    {
        return Ok(None);
    }
    let integrity = field(view, "integrity")?;
    for setting in [
        "local_reader_supported",
        "write_requested",
        "fleet_operator_attested",
        "new_writes_enabled_here",
    ] {
        require(
            flag(integrity, setting)?,
            "protected native writes/readers are not enabled",
        )?;
    }
    let servers = array(info, "servers")?;
    if servers.len() != NODES.len() {
        return Ok(None);
    }
    let mut by_endpoint = BTreeMap::new();
    for server in servers {
        by_endpoint.insert(text(server, "endpoint")?, server);
    }
    let mut disks = BTreeMap::new();
    let mut uuids = BTreeSet::new();
    for (slot, node) in NODES.into_iter().enumerate() {
        let address = format!("{node}:9000");
        let Some(server) = by_endpoint.get(address.as_str()) else {
            return Ok(None);
        };
        let [disk] = array(server, "drives")? else {
            return Ok(None);
        };
        if text(server, "state")? != "online" || text(disk, "state")? != "ok" {
            return Ok(None);
        }
        require(
            number(disk, "pool_index")? == 0
                && number(disk, "set_index")? == 0
                && number(disk, "disk_index")? == slot as u64,
            "native endpoint assigned to wrong pool/set/slot",
        )?;
        require(
            text(disk, "endpoint")? == format!("http://{address}/data/disk0")
                && text(disk, "path")? == "/data/disk0",
            "native drive endpoint/path differs from owned mount",
        )?;
        let id = text(disk, "uuid")?;
        if id.is_empty() || repaired && flag(disk, "healing")? {
            return Ok(None);
        }
        require(
            uuids.insert(native_uuid(id)?),
            "duplicate native disk identity",
        )?;
        disks.insert(node, id);
    }
    if repaired && number(field(field(field(info, "pools")?, "0")?, "0")?, "healDisks")? != 0 {
        return Ok(None);
    }
    let deployment = native_uuid(text(info, "deploymentID")?)?;
    Ok(Some(json!({"deployment": deployment, "disks": disks})))
}

pub fn member_identity(views: &Value, repaired: bool) -> Result<Option<Value>> {
    require(
        views.as_object().is_some_and(|v| {
            v.len() == NODES.len() && NODES.iter().all(|name| v.contains_key(*name))
        }),
        "missing native member observation",
    )?;
    let mut identities = Vec::with_capacity(NODES.len());
    for node in NODES {
        let Some(identity) = inspect_member(field(views, node)?, repaired)? else {
            return Ok(None);
        };
        identities.push(identity);
    }
    let first = identities.pop().expect("four member observations");
    Ok(identities
        .iter()
        .all(|view| view == &first)
        .then_some(first))
}

fn replacement_complete(value: &Value, endpoint: Option<&str>, previous: &[Value]) -> Result<bool> {
    require(
        number(value, "contractVersion")? == 2 && text(value, "scope")? == "cluster_survivor_disks",
        "unsupported native replacement-status contract",
    )?;
    let cluster = field(value, "cluster")?;
    let local = field(value, "localDiagnostics")?;
    if !flag(cluster, "definitive")?
        || !field(cluster, "reason")?.is_null()
        || !array(value, "localBlocked")?.is_empty()
        || !flag(local, "definitive")?
        || !array(local, "rootBlocked")?.is_empty()
        || !array(local, "checkpointBlocked")?.is_empty()
    {
        return Ok(false);
    }
    let mut new_target = false;
    for record in array(cluster, "records")? {
        if text(record, "state")? != "completed"
            || field(record, "verifiedAt")?
                .as_u64()
                .is_none_or(|at| at == 0)
            || !field(record, "reason")?.is_null()
        {
            return Ok(false);
        }
        let task = text(record, "taskId")?;
        let targets = array(record, "targetSlots")?;
        if task.is_empty()
            || text(record, "generation")? != task
            || text(record, "setDiskId")?.is_empty()
            || targets.is_empty()
            || targets.iter().any(|target| {
                !target
                    .as_str()
                    .and_then(|address| address.strip_prefix("http://"))
                    .and_then(|address| address.strip_suffix(":9000/data/disk0"))
                    .is_some_and(|node| NODES.contains(&node))
            })
        {
            return Ok(false);
        }
        if let Some(endpoint) = endpoint {
            new_target |= targets.len() == 1
                && targets[0].as_str() == Some(endpoint)
                && !previous.iter().any(|id| id.as_str() == Some(task));
        }
    }
    Ok(endpoint.is_none() || new_target)
}

fn heal_complete(result: &Value, minimum: u64) -> Result<bool> {
    let outcome = &result["outcome"];
    if outcome.is_null() || outcome.as_object().is_some_and(|v| v.is_empty()) {
        if matches!(
            result["summary"].as_str(),
            Some("running" | "queued" | "starting")
        ) {
            return Ok(false);
        }
        return Err("native heal omitted canonical coverage/counters".into());
    }
    let state = text(field(outcome, "execution")?, "state")?;
    if matches!(state, "pending" | "running") {
        return Ok(false);
    }
    require(
        state == "completed" && text(outcome, "coverage")? == "complete",
        "native heal failed or has partial coverage",
    )?;
    let counts = field(outcome, "counters")?;
    require(
        number(counts, "failed")? == 0
            && number(counts, "skipped")? == 0
            && number(counts, "unknown")? == 0
            && !flag(counts, "overflowed")?,
        "native heal contains unresolved/failed objects",
    )?;
    let processed = number(counts, "processed")?;
    require(
        number(counts, "healed")?.checked_add(number(counts, "unchanged")?) == Some(processed),
        "native canonical heal counters do not partition processed items",
    )?;
    require(
        processed >= minimum,
        "native scan processed fewer items than the fixed ACK prefix",
    )?;
    Ok(true)
}

fn inventory_identity(
    views: &Value,
    repaired: bool,
    endpoint: Option<&str>,
    previous: &[Value],
) -> Result<Option<Value>> {
    let identity = member_identity(views, repaired)?;
    if repaired {
        for node in NODES {
            if !replacement_complete(
                field(field(views, node)?, "replacement")?,
                endpoint,
                previous,
            )? {
                return Ok(None);
            }
        }
    }
    Ok(identity)
}

pub fn saved_proof(heal: &Value, views: &Value, required: u64) -> Result<Value> {
    require(heal_complete(heal, required)?, "native heal is unfinished")?;
    let identity = inventory_identity(views, true, None, &[])?
        .ok_or("native health/replacement is unfinished or unknown")?;
    Ok(json!({"identity": identity, "heal_counters": heal["outcome"]["counters"]}))
}

pub fn dispatch(mode: &str, request: &Value) -> Result<Value> {
    match mode {
        "member" => Ok(json!(member_identity(
            field(request, "views")?,
            flag(request, "repaired")?
        )?)),
        "replacement" | "inventory" => {
            let endpoint = field(request, "endpoint")?;
            let endpoint = if endpoint.is_null() {
                None
            } else {
                Some(
                    endpoint
                        .as_str()
                        .ok_or("invalid native replacement endpoint")?,
                )
            };
            let previous = array(request, "previous")?;
            require(
                previous.iter().all(Value::is_string),
                "invalid prior native replacement generation",
            )?;
            if mode == "replacement" {
                Ok(json!(replacement_complete(
                    field(request, "receipt")?,
                    endpoint,
                    previous
                )?))
            } else {
                Ok(json!(inventory_identity(
                    field(request, "views")?,
                    flag(request, "repaired")?,
                    endpoint,
                    previous
                )?))
            }
        }
        "heal" => Ok(json!(heal_complete(
            field(request, "receipt")?,
            number(request, "minimum_objects")?
        )?)),
        _ => Err("unknown native health mode".into()),
    }
}
