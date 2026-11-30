//! Pure admission of captured Docker identities, capacity and teardown receipts.
use crate::{array, counter, field, invalid, string};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

const ROLES: [&str; 2] = ["guests", "s3"];
const PROJECT: &str = "com.docker.compose.project";
const SERVICE: &str = "com.docker.compose.service";

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    let text = string(field(value, key)?)?;
    if text.is_empty() || text.contains('\0') {
        return Err(invalid("Empty or NUL runtime identity"));
    }
    Ok(text)
}
fn id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn labels(value: &Value) -> io::Result<&Value> {
    let labels = field(field(value, "Config")?, "Labels")?;
    if !labels.is_object() {
        return Err(invalid("Expected Docker labels"));
    }
    Ok(labels)
}
fn snapshot(value: &Value) -> io::Result<&serde_json::Map<String, Value>> {
    value
        .as_object()
        .filter(|map| map.len() == ROLES.len() && ROLES.iter().all(|role| map.contains_key(*role)))
        .ok_or_else(|| invalid("incomplete infrastructure"))
}
fn inventory(request: &Value) -> io::Result<Value> {
    let project = text(request, "project")?;
    let root = text(request, "root")?;
    let mut found = BTreeMap::new();
    let mut identifiers = BTreeSet::new();
    for container in array(field(request, "containers")?)? {
        let labels = labels(container)?;
        let role = text(labels, SERVICE)?;
        if !ROLES.contains(&role) {
            continue;
        }
        if labels[PROJECT] != project || found.contains_key(role) {
            return Err(invalid("foreign/duplicate infrastructure"));
        }
        if labels["com.docker.compose.project.working_dir"] != root {
            return Err(invalid("infrastructure belongs to another checkout"));
        }
        let identifier = text(container, "Id")?;
        if !id(identifier) || !identifiers.insert(identifier) {
            return Err(invalid("invalid/duplicate Docker infrastructure ID"));
        }
        found.insert(role, container.clone());
    }
    let result = json!(found);
    snapshot(&result)?;
    volume_names(project, &result)?;
    Ok(result)
}
fn volume_names(project: &str, values: &Value) -> io::Result<Vec<String>> {
    let expected = format!("{project}_state");
    for (role, container) in snapshot(values)? {
        let mounted: Vec<_> = array(field(container, "Mounts")?)?
            .iter()
            .filter(|mount| mount["Type"] == "volume")
            .collect();
        if role == "guests" {
            if mounted.len() != 1
                || mounted[0]["Name"] != expected
                || mounted[0]["Destination"] != "/state"
                || mounted[0]["RW"] != true
            {
                return Err(invalid("expected the one owned guest-state volume"));
            }
        } else if !mounted.is_empty() {
            return Err(invalid("router has unexpected persistent storage"));
        }
    }
    Ok(vec![expected])
}
fn volumes(request: &Value) -> io::Result<Value> {
    let project = text(request, "project")?;
    let expected = volume_names(project, field(request, "containers")?)?;
    let mut found = BTreeMap::new();
    for volume in array(field(request, "inspected")?)? {
        let name = text(volume, "Name")?;
        if field(volume, "Labels")?[PROJECT] != project || found.contains_key(name) {
            return Err(invalid("foreign or duplicate guest disks"));
        }
        found.insert(name.to_owned(), text(volume, "CreatedAt")?.to_owned());
    }
    if found.keys().cloned().collect::<Vec<_>>() != expected {
        return Err(invalid(
            "volume inspection differs from the owned mount roster",
        ));
    }
    Ok(json!(found))
}
fn identity(container: &Value) -> io::Result<Value> {
    let state = field(container, "State")?;
    Ok(
        json!({"Id":text(container,"Id")?,"RestartCount":counter(field(container,"RestartCount")?)?,
        "StartedAt":text(state,"StartedAt")?,"Pid":counter(field(state,"Pid")?)?}),
    )
}
fn survivors(request: &Value) -> io::Result<Value> {
    let target = field(request, "target")?;
    let excluded = if target.is_null() {
        None
    } else {
        Some(string(target)?)
    };
    if excluded.is_some_and(|role| !ROLES.contains(&role)) {
        return Err(invalid("Unknown infrastructure fault target"));
    }
    let before = snapshot(field(request, "before")?)?;
    let after = snapshot(field(request, "after")?)?;
    for role in ROLES {
        if Some(role) != excluded
            && (identity(&before[role])? != identity(&after[role])?
                || after[role]["State"]["Running"] != true
                || counter(field(field(&after[role], "State")?, "Pid")?)? == 0)
        {
            return Err(invalid(format!("survivor restarted or stopped: {role}")));
        }
    }
    Ok(Value::Null)
}
fn actor_id(request: &Value) -> io::Result<Value> {
    let name = text(request, "name")?;
    let listing = field(request, "listing")?
        .as_str()
        .ok_or_else(|| invalid("Invalid Docker actor listing"))?;
    let mut found = None;
    for line in listing.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2 {
            return Err(invalid("Invalid Docker actor listing"));
        }
        if fields[1].split(',').any(|value| value == name)
            && (!id(fields[0]) || found.replace(fields[0]).is_some())
        {
            return Err(invalid("invalid or ambiguous full actor container ID"));
        }
    }
    Ok(json!(found))
}
fn actor(request: &Value) -> io::Result<Value> {
    let values = array(field(request, "inspected")?)?;
    if values.len() != 1 {
        return Err(invalid("Expected one inspected actor"));
    }
    let value = &values[0];
    let labels = labels(value)?;
    let identifier = text(request, "id")?;
    if !id(identifier)
        || value["Id"] != identifier
        || value["Name"] != format!("/{}", text(request, "name")?)
        || labels[PROJECT] != text(request, "project")?
        || labels["com.docker.compose.project.working_dir"] != text(request, "root")?
        || labels[SERVICE] != "tools"
        || labels["com.docker.compose.oneoff"] != "True"
    {
        return Err(invalid("actor does not belong to this Compose project"));
    }
    Ok(value.clone())
}
fn actor_stopped(value: &Value) -> io::Result<Value> {
    if value.is_null() {
        return Ok(json!(true));
    }
    let state = field(value, "State")?;
    let status = text(state, "Status")?;
    let running = field(state, "Running")?
        .as_bool()
        .ok_or_else(|| invalid("Invalid actor running state"))?;
    let pid = counter(field(state, "Pid")?)?;
    Ok(json!(
        ["exited", "dead"].contains(&status) && !running && pid == 0
    ))
}
fn fixture(request: &Value) -> io::Result<Value> {
    let fixture = field(request, "fixture")?;
    let project = text(request, "project")?;
    let expected = field(fixture, "volumes")?;
    let current = field(request, "volumes")?;
    if fixture["stage"] != "ready"
        || fixture["project"] != project
        || expected != current
        || !current.as_object().is_some_and(|volumes| {
            volumes.len() == 1
                && volumes
                    .get(&format!("{project}_state"))
                    .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        })
    {
        return Err(invalid(
            "fixture is unready or guest disks changed; preserve and diagnose",
        ));
    }
    Ok(json!(true))
}
fn free(space: &Value, minimum: u64) -> io::Result<()> {
    let available = counter(field(space, "free_bytes")?)?;
    if available < minimum {
        return Err(invalid(format!(
            "Docker disk safety floor: {available} < {minimum} bytes"
        )));
    }
    Ok(())
}
fn retirement(request: &Value) -> io::Result<Value> {
    let fixture = field(request, "fixture")?;
    let expected = if fixture.is_null() {
        Value::Null
    } else {
        json!(text(fixture, "id")?)
    };
    let proof = field(request, "teardown")?;
    let keys: BTreeSet<_> = ["containers", "volumes", "networks", "build_tag"]
        .into_iter()
        .collect();
    let remaining = field(proof, "remaining")?
        .as_object()
        .ok_or_else(|| invalid("invalid teardown proof; preserving the old witness"))?;
    if field(proof, "fixture_id")? != &expected
        || proof["project"] != text(request, "project")?
        || proof["finished"] != true
        || remaining
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            != keys
        || remaining
            .values()
            .any(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(invalid(
            "invalid teardown proof; preserving the old witness",
        ));
    }
    Ok(json!(true))
}
pub fn evaluate(mode: &str, request: &Value) -> io::Result<Value> {
    match mode {
        "inventory" => inventory(request),
        "volume-names" => Ok(json!(volume_names(
            text(request, "project")?,
            field(request, "containers")?
        )?)),
        "volumes" => volumes(request),
        "identity" => identity(field(request, "container")?),
        "survivors" => survivors(request),
        "actor-id" => actor_id(request),
        "actor" => actor(request),
        "actor-stopped" => actor_stopped(field(request, "actor")?),
        "fixture" => fixture(request),
        "free-space" => {
            free(
                field(request, "space")?,
                counter(field(request, "minimum")?)?,
            )?;
            Ok(Value::Null)
        }
        "capacity" => {
            let info = field(request, "info")?;
            if info["Architecture"] != "aarch64" {
                return Err(invalid("the pinned Ceph guest/packages require ARM64"));
            }
            if counter(field(info, "MemTotal")?)? < 22 * 1024_u64.pow(3)
                || counter(field(info, "NCPU")?)? < 11
            {
                return Err(invalid(
                    "the independent-observer lab requires 11 CPUs / 22 GiB Docker RAM",
                ));
            }
            free(field(request, "space")?, 25 * 1024_u64.pow(3))?;
            Ok(Value::Null)
        }
        "retirement" => retirement(request),
        _ => Err(invalid("Unknown Ceph runtime admission operation")),
    }
}
