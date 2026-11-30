//! Pure checks of captured Docker role, storage and process identities.
use crate::{Result, array, field, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
const SERVICES: [&str; 10] = [
    "garage0", "garage1", "garage2", "garage3", "garage4", "garage5", "garage6", "garage7",
    "garage8", "s3",
];
const PROJECT_LABEL: &str = "com.docker.compose.project";
const SERVICE_LABEL: &str = "com.docker.compose.service";
const RUST_LABEL: &str = "com.muzammilar.garage.s3-driver";
fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))
}
fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Expected nonempty runtime identity"))
}
fn strings(value: &Value) -> Result<Vec<String>> {
    let values: Vec<String> = decode(value)?;
    if values.iter().any(String::is_empty) {
        return Err(invalid("Empty runtime identity"));
    }
    Ok(values)
}
fn snapshot(value: &Value) -> Result<&serde_json::Map<String, Value>> {
    let values = value
        .as_object()
        .ok_or_else(|| invalid("Expected runtime snapshot"))?;
    if values.len() != 10 || SERVICES.iter().any(|n| !values.contains_key(*n)) {
        return Err(invalid("Incomplete infrastructure inventory"));
    }
    Ok(values)
}
#[derive(Deserialize)]
struct Config {
    #[serde(rename = "Labels")]
    labels: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Labeled {
    #[serde(rename = "Config")]
    config: Config,
}
fn labels(value: &Value) -> Result<BTreeMap<String, String>> {
    Ok(decode::<Labeled>(value)?.config.labels)
}
#[derive(Deserialize)]
struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Destination")]
    destination: String,
    #[serde(rename = "RW")]
    writable: Option<bool>,
}
#[derive(Deserialize)]
struct Mounted {
    #[serde(rename = "Mounts")]
    mounts: Vec<Mount>,
}
fn mounts(value: &Value) -> Result<Vec<Mount>> {
    Ok(decode::<Mounted>(value)?.mounts)
}
fn mounted(value: &Value, destination: &str) -> Result<String> {
    let names = mounts(value)?
        .into_iter()
        .filter(|m| m.kind == "volume" && m.destination == destination)
        .map(|m| {
            m.name
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("Missing named volume"))
        })
        .collect::<Result<Vec<_>>>()?;
    if names.len() != 1 {
        return Err(invalid(format!(
            "Expected one owned volume at {destination}"
        )));
    }
    Ok(names.into_iter().next().unwrap())
}
fn volume_names(containers: &Value) -> Result<Vec<String>> {
    let mut names = BTreeSet::new();
    for value in snapshot(containers)?.values() {
        for mount in mounts(value)? {
            if mount.kind == "volume" {
                names.insert(
                    mount
                        .name
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| invalid("Missing named volume"))?,
                );
            }
        }
    }
    Ok(names.into_iter().collect())
}
fn inventory(request: &Value) -> Result<Value> {
    let project = text(field(request, "project")?)?;
    let root = text(field(request, "root")?)?;
    let mut found = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for container in array(field(request, "containers")?)? {
        let labels = labels(container)?;
        let role = labels
            .get(SERVICE_LABEL)
            .ok_or_else(|| invalid("Missing service label"))?;
        if !SERVICES.contains(&role.as_str()) {
            continue;
        }
        if labels.get(PROJECT_LABEL).map(String::as_str) != Some(project)
            || found.contains_key(role)
        {
            return Err(invalid(format!("foreign or duplicate service: {role}")));
        }
        if labels
            .get("com.docker.compose.project.working_dir")
            .map(String::as_str)
            != Some(root)
        {
            return Err(invalid(format!(
                "infrastructure belongs to another checkout: {role}"
            )));
        }
        let id = text(field(container, "Id")?)?;
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !ids.insert(id)
        {
            return Err(invalid("Duplicate/invalid Docker container ID"));
        }
        let disks: Vec<_> = mounts(container)?
            .into_iter()
            .filter(|m| m.kind == "volume")
            .collect();
        if role == "s3" {
            if !disks.is_empty() {
                return Err(invalid("Router has unexpected persistent storage"));
            }
        } else {
            let ordinal = role.strip_prefix("garage").unwrap();
            if disks.len() != 2 {
                return Err(invalid("Expected separate Garage metadata/data volumes"));
            }
            for (destination, prefix) in [("/meta", "meta"), ("/data", "data")] {
                let expected = format!("{project}_{prefix}{ordinal}");
                let matching: Vec<_> = disks
                    .iter()
                    .filter(|m| m.destination == destination)
                    .collect();
                if matching.len() != 1
                    || matching[0].name.as_deref() != Some(expected.as_str())
                    || matching[0].writable != Some(true)
                {
                    return Err(invalid(format!(
                        "Garage {role} storage role differs at {destination}"
                    )));
                }
            }
        }
        found.insert(role.clone(), container.clone());
    }
    let value = json!(found);
    snapshot(&value)?;
    Ok(value)
}
#[derive(Deserialize)]
struct Volume {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "CreatedAt")]
    created: String,
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}
fn volumes(request: &Value) -> Result<Value> {
    let project = text(field(request, "project")?)?;
    let expected: BTreeSet<_> = volume_names(field(request, "containers")?)?
        .into_iter()
        .collect();
    let mut found = BTreeMap::new();
    for raw in array(field(request, "inspected")?)? {
        let v: Volume = decode(raw)?;
        if v.name.is_empty()
            || v.created.is_empty()
            || v.labels
                .as_ref()
                .and_then(|m| m.get(PROJECT_LABEL))
                .map(String::as_str)
                != Some(project)
        {
            return Err(invalid("foreign volume"));
        }
        if found.insert(v.name, v.created).is_some() {
            return Err(invalid("duplicate inspected volume"));
        }
    }
    if found.keys().cloned().collect::<BTreeSet<_>>() != expected {
        return Err(invalid(
            "Volume inspection differs from mounted volume roster",
        ));
    }
    Ok(json!(found))
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ProcessState {
    started_at: String,
    pid: u64,
}
#[derive(Deserialize)]
struct Process {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "RestartCount")]
    restarts: u64,
    #[serde(rename = "State")]
    state: ProcessState,
}
fn identity(value: &Value) -> Result<Value> {
    let c: Process = decode(value)?;
    if c.id.is_empty() || c.state.started_at.is_empty() {
        return Err(invalid("Missing process identity"));
    }
    Ok(
        json!({"Id":c.id,"RestartCount":c.restarts,"StartedAt":c.state.started_at,"Pid":c.state.pid}),
    )
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RunningState {
    running: bool,
    started_at: String,
    health: Option<Health>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Health {
    status: String,
}
#[derive(Deserialize)]
struct Running {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "State")]
    state: RunningState,
}
fn running(value: &Value) -> Result<Running> {
    let c: Running = decode(value)?;
    if c.id.is_empty() || c.state.started_at.is_empty() {
        return Err(invalid("Missing retained process identity"));
    }
    Ok(c)
}
fn survivors(request: &Value) -> Result<Value> {
    let before = snapshot(field(request, "before")?)?;
    let after = snapshot(field(request, "after")?)?;
    let target = text(field(request, "target")?)?;
    if !SERVICES.contains(&target) {
        return Err(invalid("Unknown fault target"));
    }
    for role in SERVICES {
        if role != target
            && (identity(&before[role])? != identity(&after[role])?
                || !running(&after[role])?.state.running)
        {
            return Err(invalid(format!("survivor restarted or stopped: {role}")));
        }
    }
    Ok(json!(true))
}
fn stage(request: &Value) -> Result<Value> {
    let fixture = field(request, "fixture")?;
    let initializing = field(request, "allow_initializing")?
        .as_bool()
        .ok_or_else(|| invalid("Expected initializing flag"))?;
    let stage = fixture.get("stage").and_then(Value::as_str);
    if stage != Some("ready") && !(initializing && stage == Some("initializing")) {
        return Err(invalid(
            "interrupted bootstrap requires diagnosis; no seed or oracle is overwritten",
        ));
    }
    Ok(json!(true))
}
fn healthy(containers: &Value) -> Result<bool> {
    for c in snapshot(containers)?.values() {
        let c = running(c)?;
        if !c.state.running || c.state.health.as_ref().map(|h| h.status.as_str()) != Some("healthy")
        {
            return Ok(false);
        }
    }
    Ok(true)
}
fn fixture(request: &Value) -> Result<Value> {
    let value = field(request, "fixture")?;
    let expected: BTreeMap<String, String> = decode(field(value, "volumes")?)?;
    let actual: BTreeMap<String, String> = decode(field(request, "volumes")?)?;
    let mounted: BTreeSet<_> = volume_names(field(request, "containers")?)?
        .into_iter()
        .collect();
    if text(field(value, "project")?)? != text(field(request, "project")?)?
        || expected != actual
        || actual.keys().cloned().collect::<BTreeSet<_>>() != mounted
        || actual.values().any(String::is_empty)
    {
        return Err(invalid(
            "fixture storage changed; preserve evidence and diagnose before proceeding",
        ));
    }
    if !healthy(field(request, "containers")?)? {
        return Err(invalid("fixture has stopped members"));
    }
    Ok(json!(true))
}
#[derive(Deserialize)]
struct Resources {
    containers: Vec<String>,
    volumes: BTreeMap<String, String>,
    networks: Vec<String>,
    daemon: Value,
}
fn rust_containers(request: &Value) -> Result<Vec<String>> {
    let project = text(field(request, "project")?)?;
    let root = text(field(request, "root")?)?;
    let containers = field(request, "containers")?;
    let mut expected = Vec::new();
    for (role, c) in snapshot(containers)? {
        let label = labels(c)?;
        if label
            .get("com.docker.compose.project.working_dir")
            .map(String::as_str)
            != Some(root)
            || label.get(PROJECT_LABEL).map(String::as_str) != Some(project)
            || label.get(SERVICE_LABEL) != Some(role)
        {
            return Err(invalid("Rust resource belongs to another checkout"));
        }
        expected.push(text(field(c, "Id")?)?.to_owned());
    }
    expected.sort();
    if expected.iter().collect::<BTreeSet<_>>().len() != 10 {
        return Err(invalid("Duplicate Rust container identity"));
    }
    Ok(expected)
}
fn rust_roster(request: &Value) -> Result<Value> {
    let expected = rust_containers(request)?;
    let mut listed = strings(field(request, "listed_containers")?)?;
    listed.sort();
    if listed != expected {
        return Err(invalid("Unreceipted same-project container"));
    }
    let disks: BTreeMap<String, String> = decode(field(request, "volumes")?)?;
    if disks.values().any(String::is_empty)
        || disks.keys().cloned().collect::<BTreeSet<_>>()
            != volume_names(field(request, "containers")?)?
                .into_iter()
                .collect()
    {
        return Err(invalid("Rust volume roster differs from mounted storage"));
    }
    let names = strings(field(request, "listed_volumes")?)?;
    if names.len() != disks.len()
        || names.into_iter().collect::<BTreeSet<_>>() != disks.keys().cloned().collect()
    {
        return Err(invalid("Unreceipted same-project volume"));
    }
    let networks = strings(field(request, "networks")?)?;
    if networks.len() != 1 || networks != strings(field(request, "named_networks")?)? {
        return Err(invalid("Unreceipted or ambiguous project network"));
    }
    let daemon = field(request, "daemon")?;
    text(field(daemon, "id")?)?;
    let endpoint = text(field(daemon, "endpoint")?)?;
    if !endpoint.starts_with("unix:///") {
        return Err(invalid("Expected local Rust daemon binding"));
    }
    Ok(json!({"containers":expected,"volumes":disks,"networks":networks,"daemon":daemon}))
}
fn cold(request: &Value, restarted: bool) -> Result<Value> {
    let before = snapshot(field(request, "before")?)?;
    let after = snapshot(field(request, "after")?)?;
    for role in SERVICES {
        let old = running(&before[role])?;
        let new = running(&after[role])?;
        if old.id != new.id {
            return Err(invalid(format!("retained container changed: {role}")));
        }
        if restarted {
            if old.state.started_at == new.state.started_at
                || !new.state.running
                || new.state.health.as_ref().map(|h| h.status.as_str()) != Some("healthy")
            {
                return Err(invalid(format!(
                    "expected retained container with a restarted process: {role}"
                )));
            }
        } else if new.state.running {
            return Err(invalid("full shutdown did not stop every owned process"));
        }
    }
    Ok(json!({"retained_containers":10}))
}
fn disk_transition(request: &Value) -> Result<Value> {
    let intent = field(request, "intent")?;
    let target = text(field(intent, "target")?)?;
    survivors(
        &json!({"before":field(request,"before")?,"after":field(request,"after")?,"target":target}),
    )?;
    let before = snapshot(field(request, "before")?)?;
    let after = snapshot(field(request, "after")?)?;
    let old = &before[target];
    let new = &after[target];
    let label = labels(new)?;
    if field(new, "Id")? == field(old, "Id")?
        || text(field(new, "Image")?)? != text(field(old, "Image")?)?
        || label.get(RUST_LABEL).map(String::as_str) != Some("rust")
        || mounted(new, "/data")? != text(field(intent, "data")?)?
        || mounted(new, "/meta")? != text(field(intent, "metadata")?)?
    {
        return Err(invalid(
            "Rust replacement changed the bound target identity or mount mapping",
        ));
    }
    let prior: Resources = decode(field(intent, "resources")?)?;
    let current: Resources = decode(field(request, "resources")?)?;
    let mut ids: BTreeSet<_> = prior.containers.iter().map(String::as_str).collect();
    ids.remove(text(field(old, "Id")?)?);
    ids.insert(text(field(new, "Id")?)?);
    let expected: Vec<_> = ids.into_iter().collect();
    let data = text(field(intent, "data")?)?;
    let changed: BTreeSet<_> = prior
        .volumes
        .iter()
        .filter(|(name, created)| current.volumes.get(*name) != Some(*created))
        .map(|(name, _)| name.as_str())
        .collect();
    if current
        .containers
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        != expected
        || current.networks != prior.networks
        || current.daemon != prior.daemon
        || current.volumes.keys().ne(prior.volumes.keys())
        || changed != BTreeSet::from([data])
    {
        return Err(invalid(
            "Rust disk replacement changed unrelated fixture resources",
        ));
    }
    Ok(field(request, "resources")?.clone())
}
fn rust_volume(request: &Value) -> Result<Value> {
    let values = array(field(request, "inspected")?)?;
    if values.len() != 1 {
        return Err(invalid("Ambiguous Rust disk inspection"));
    }
    let raw = &values[0];
    let v: Volume = decode(raw)?;
    if v.name != text(field(request, "name")?)?
        || v.created != text(field(request, "created")?)?
        || v.labels
            .as_ref()
            .and_then(|m| m.get(PROJECT_LABEL))
            .map(String::as_str)
            != Some(text(field(request, "project")?)?)
        || v.labels
            .as_ref()
            .and_then(|m| m.get(RUST_LABEL))
            .map(String::as_str)
            != Some("rust")
    {
        return Err(invalid(format!(
            "Volume differs from the Rust disk receipt: {}",
            v.name
        )));
    }
    Ok(raw.clone())
}
pub fn request(value: &Value) -> Result<Value> {
    match text(field(value, "mode")?)? {
        "inventory" => inventory(value),
        "volume-names" => Ok(json!(volume_names(field(value, "containers")?)?)),
        "volumes" => volumes(value),
        "mounted" => Ok(json!(mounted(
            field(value, "container")?,
            text(field(value, "destination")?)?
        )?)),
        "identity" => identity(field(value, "container")?),
        "survivors" => survivors(value),
        "stage" => stage(value),
        "fixture" => fixture(value),
        "healthy" => Ok(json!(healthy(field(value, "containers")?)?)),
        "rust-checkout" => Ok(json!(rust_containers(value)?)),
        "rust-roster" => rust_roster(value),
        "offline" => cold(value, false),
        "restarted" => cold(value, true),
        "disk-transition" => disk_transition(value),
        "rust-volume" => rust_volume(value),
        _ => Err(invalid("Unknown runtime evidence mode")),
    }
}
