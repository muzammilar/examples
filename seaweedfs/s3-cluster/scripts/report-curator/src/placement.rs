//! Resolve the allowlisted fault target from observed ownership.
use super::{field, invalid, metadata};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

fn master(state: &Value) -> io::Result<&str> {
    let address = field(state, "Leader")?
        .as_str()
        .ok_or_else(|| invalid("Invalid native master leader address"))?;
    let (name, port) = address
        .split_once(':')
        .ok_or_else(|| invalid("Invalid native master leader address"))?;
    let is_leader = match state.get("IsLeader") {
        None => false, // SeaweedFS omits the false value on followers.
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid("Invalid native master leadership flag")),
    };
    if !matches!(name, "master0" | "master1" | "master2")
        || !matches!(port, "9333" | "9333.19333")
        || is_leader != (name == "master0")
    {
        return Err(invalid("Invalid or inconsistent native master leadership"));
    }
    Ok(name)
}

#[derive(Deserialize)]
struct Replica {
    node: u8,
    files: u64,
}

fn data(state: Value) -> io::Result<String> {
    let placement: BTreeMap<String, Vec<Replica>> =
        serde_json::from_value(state).map_err(io::Error::other)?;
    let mut owner = None;
    for replica in placement.values().flatten() {
        if replica.node >= 9 {
            return Err(invalid("Unowned node in native data placement"));
        }
        if replica.files > 0 {
            owner = Some(owner.map_or(replica.node, |value: u8| value.min(replica.node)));
        }
    }
    owner
        .map(|node| format!("volume{node}"))
        .ok_or_else(|| invalid("no known nonempty data owner"))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Etcd,
    Master,
    Data,
}

#[derive(Deserialize)]
struct Request {
    kind: Kind,
    state: Value,
}

pub(super) fn target(request: Value) -> io::Result<Value> {
    let Request { kind, state } = serde_json::from_value(request).map_err(io::Error::other)?;
    match kind {
        Kind::Etcd => Ok(json!(metadata::leader(state)?)),
        Kind::Master => Ok(json!(master(&state)?)),
        Kind::Data => Ok(json!(data(state)?)),
    }
}
