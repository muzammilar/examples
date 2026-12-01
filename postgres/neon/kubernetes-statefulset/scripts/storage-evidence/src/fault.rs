//! Compose fault custody and completed writer evidence; no runtime transport.
use crate::{Result, lsn};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Deserialize)]
struct Mount {
    name: String,
    destination: String,
    writable: bool,
}
#[derive(Deserialize)]
struct Container {
    id: String,
    name: String,
    project: String,
    service: String,
    root: String,
    running: bool,
    started: String,
    mounts: Vec<Mount>,
}
#[derive(Deserialize)]
struct Volume {
    name: String,
    project: String,
    role: String,
    created: String,
    driver: String,
}
#[derive(Deserialize)]
struct Admission {
    #[serde(rename = "fault_mode")]
    mode: String,
    project: String,
    root: String,
    selected: String,
    target: String,
    containers: Vec<Container>,
    volume: Option<Volume>,
}
fn target(mode: &str, service: &str) -> Result<bool> {
    match (mode, service) {
        ("process", "sk0" | "sk1" | "sk2") | ("disk", "sk0") => Ok(false),
        ("compute", "compute") => Ok(false),
        ("cache", "compute") => Ok(true),
        _ => Err("unexpected Neon fault mode/target".into()),
    }
}
fn identifier(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn role(value: &str) -> bool {
    matches!(
        value,
        "compute"
            | "branch"
            | "broker"
            | "pageserver"
            | "s3"
            | "sk0"
            | "sk1"
            | "sk2"
            | "pg0"
            | "pg1"
            | "pg2"
    ) || (0..9).any(|i| value == format!("garage{i}"))
}
fn admit(input: Admission) -> Result<Value> {
    if input.project.is_empty() || !input.root.starts_with('/') || input.root.ends_with('/') {
        return Err("missing owned Compose project/root".into());
    }
    let mut ids = BTreeSet::new();
    let mut roles = BTreeSet::new();
    let mut survivors = BTreeMap::new();
    let selected = input
        .containers
        .iter()
        .find(|c| c.id == input.selected)
        .ok_or("selected target is absent")?;
    if selected.service != input.target {
        return Err("selected service changed".into());
    }
    let compute_disk = target(&input.mode, &selected.service)?;
    let remove = input.mode == "disk" || compute_disk;
    for container in &input.containers {
        if !identifier(&container.id)
            || !ids.insert(&container.id)
            || !roles.insert(&container.service)
            || !role(&container.service)
            || container.project != input.project
            || container.root != input.root
            || !container.running
            || container.started.is_empty()
            || !container.name.starts_with('/')
        {
            return Err("foreign, duplicate or stopped Neon member".into());
        }
        if container.id != input.selected {
            survivors.insert(
                &container.id,
                json!({"name":container.name,"started_at":container.started}),
            );
        }
    }
    if survivors.is_empty() {
        return Err("missing Neon survivors".into());
    }
    let volume = if remove {
        let destination = if compute_disk {
            "/var/db/postgres"
        } else {
            "/data"
        };
        let mounts: Vec<_> = selected
            .mounts
            .iter()
            .filter(|m| m.destination == destination)
            .collect();
        if mounts.len() != 1 || !mounts[0].writable {
            return Err("missing exact writable fault volume".into());
        }
        let volume = input.volume.ok_or("missing fault volume inspection")?;
        if volume.name != mounts[0].name
            || volume.name.is_empty()
            || volume.project != input.project
            || volume.role != selected.service
            || volume.created.is_empty()
            || volume.driver != "local"
        {
            return Err("foreign fault volume".into());
        }
        json!(volume.name)
    } else {
        if input.volume.is_some() {
            return Err("unexpected volume deletion authority".into());
        }
        Value::Null
    };
    Ok(
        json!({"target":selected.service,"id":selected.id,"started":selected.started,"volume":volume,"survivors":survivors}),
    )
}
#[derive(Deserialize)]
struct Survivor {
    name: String,
    started_at: String,
}
#[derive(Deserialize)]
struct SurvivorInput {
    expected: BTreeMap<String, Survivor>,
    containers: Vec<Container>,
    project: String,
    root: String,
}
fn survivors(input: SurvivorInput) -> Result<Value> {
    let mut seen = BTreeSet::new();
    if input.expected.is_empty() {
        return Err("missing survivor roster".into());
    }
    for c in input.containers {
        let old = input.expected.get(&c.id).ok_or("unexpected survivor")?;
        if !identifier(&c.id)
            || !seen.insert(c.id.clone())
            || !c.running
            || c.name != old.name
            || c.started != old.started_at
            || c.project != input.project
            || c.root != input.root
        {
            return Err("unrelated member restarted, stopped or replaced".into());
        }
    }
    if seen.len() != input.expected.len() {
        return Err("missing survivor".into());
    }
    Ok(json!(true))
}
#[derive(Deserialize)]
struct Record {
    at: f64,
    first: u64,
    count: u64,
    stage: String,
    #[serde(default)]
    flush_lsn: String,
}
#[derive(Deserialize)]
struct Journal {
    journal: String,
    after: f64,
    #[serde(default)]
    complete: bool,
}
fn journal(input: Journal) -> Result<Value> {
    if !input.after.is_finite() || input.journal.contains('\0') {
        return Err("invalid writer journal".into());
    }
    let mut prior = 0.;
    let mut pending = None;
    let mut ranges = BTreeMap::new();
    let mut rows = 0u64;
    let mut ambiguous = 0u64;
    let mut progress = 0u64;
    let mut parts = input.journal.split('\n').collect::<Vec<_>>();
    let tail = parts.pop().unwrap_or_default();
    if input.complete && !tail.is_empty() {
        return Err("torn completed writer journal".into());
    }
    for line in parts {
        let r: Record = serde_json::from_str(line)?;
        if !r.at.is_finite()
            || r.at < prior
            || r.count == 0
            || r.first.checked_add(r.count).is_none()
        {
            return Err("invalid writer range/time".into());
        }
        prior = r.at;
        match r.stage.as_str() {
            "attempt" => {
                let end = r.first + r.count;
                let overlaps = ranges
                    .range(..=r.first)
                    .next_back()
                    .is_some_and(|(_, end): (&u64, &u64)| *end > r.first)
                    || ranges
                        .range(r.first..)
                        .next()
                        .is_some_and(|(start, _)| *start < end);
                if pending.is_some() || overlaps {
                    return Err("duplicate or unresolved writer attempt".into());
                }
                ranges.insert(r.first, end);
                pending = Some((r.first, r.count));
            }
            "ack" | "ambiguous" => {
                if pending.take() != Some((r.first, r.count)) {
                    return Err("writer outcome has no matching attempt".into());
                }
                if r.stage == "ack" {
                    lsn(&r.flush_lsn)?;
                    rows = rows.checked_add(r.count).ok_or("ACK total overflow")?;
                    progress += u64::from(r.at > input.after);
                } else {
                    ambiguous += 1;
                }
            }
            _ => return Err("unknown writer stage".into()),
        }
    }
    if input.complete && pending.is_some() {
        return Err("unresolved final writer attempt".into());
    }
    Ok(json!({"acknowledged_rows":rows,"ambiguous_batches":ambiguous,"progress":progress}))
}
#[derive(Deserialize)]
struct Report {
    #[serde(rename = "fault_mode")]
    mode: String,
    case: String,
    observations: Value,
    target: String,
    survivors: BTreeMap<String, Survivor>,
    volume: Option<String>,
    recovered: f64,
    final_seconds: f64,
    statuses: Value,
    before_wal: Value,
    before_lsn: String,
    frozen_lsn: String,
    reconciliation: Value,
    journal: String,
}
fn report(input: Report) -> Result<Value> {
    let disk = target(&input.mode, &input.target)? || input.mode == "disk";
    if !input.case.starts_with(&format!("{}-", input.mode))
        || input.case.len() != input.mode.len() + 16
        || input.survivors.is_empty()
        || disk != input.volume.is_some()
        || !input.recovered.is_finite()
        || input.recovered < 0.
        || !input.final_seconds.is_finite()
        || input.final_seconds < input.recovered
    {
        return Err("invalid completed fault report".into());
    }
    if !crate::wal_ready(serde_json::from_value(
        json!({"cutoff":input.before_lsn,"status":input.before_wal}),
    )?)? || !crate::wal_ready(serde_json::from_value(
        json!({"cutoff":input.frozen_lsn,"status":input.statuses}),
    )?)? {
        return Err("completed fault lacks all three WAL copies".into());
    }
    let counts = journal(Journal {
        journal: input.journal,
        after: 0.,
        complete: true,
    })?;
    let acknowledged = counts["acknowledged_rows"]
        .as_u64()
        .ok_or("invalid ACK total")?;
    for key in [
        "missing_acknowledged",
        "wrong_or_duplicate",
        "partial_transactions",
    ] {
        if input.reconciliation.get(key).and_then(Value::as_u64) != Some(0) {
            return Err("failed recovery reconciliation".into());
        }
    }
    if acknowledged == 0
        || input
            .reconciliation
            .get("acknowledged_rows")
            .and_then(Value::as_u64)
            .is_none_or(|n| n < acknowledged)
        || input
            .reconciliation
            .get("observed_attempted_rows")
            .and_then(Value::as_u64)
            .is_none_or(|n| n < acknowledged)
    {
        return Err("missing acknowledged recovery rows".into());
    }
    let survivors: BTreeMap<_, _> = input
        .survivors
        .into_iter()
        .map(|(id, s)| (id, json!({"name":s.name,"started_at":s.started_at})))
        .collect();
    Ok(
        json!({"case":input.case,"observations":input.observations,"target":input.target,
        "unchanged_survivors":survivors,"scope":if disk {"empty owned volume replacement"}else{"SIGKILL with retained volume"},
        "removed_volume":input.volume,"recovery_seconds_including_30s_hold":input.recovered,
        "final_verified_seconds":input.final_seconds,"acknowledged_rows":acknowledged,
        "ambiguous_batches":counts["ambiguous_batches"],"wal_status":input.statuses,"before_wal_status":input.before_wal,
        "before_frozen_ack_lsn":input.before_lsn,"frozen_ack_lsn":input.frozen_lsn,"reconciliation":input.reconciliation}),
    )
}
#[derive(Deserialize)]
struct Recovery {
    fault_mode: String,
    before: Value,
    after: Value,
    before_volume: Option<Volume>,
    after_volume: Option<Volume>,
}
fn recovered(input: Recovery) -> Result<Value> {
    let service = input.before["target"]
        .as_str()
        .ok_or("missing original target")?;
    target(&input.fault_mode, service)?;
    let before = input.before["id"]
        .as_str()
        .ok_or("missing original target ID")?;
    let after = input.after["id"]
        .as_str()
        .ok_or("missing recovered target ID")?;
    let old_start = input.before["started"]
        .as_str()
        .ok_or("missing original process start")?;
    let new_start = input.after["started"]
        .as_str()
        .ok_or("missing recovered process start")?;
    if old_start.is_empty() || new_start.is_empty() || old_start == new_start {
        return Err("recovery did not start a new target process".into());
    }
    if !identifier(before)
        || !identifier(after)
        || input.before["target"] != input.after["target"]
        || input.before["survivors"] != input.after["survivors"]
        || input.before["volume"] != input.after["volume"]
    {
        return Err("recovery changed fault custody or unrelated members".into());
    }
    if matches!(input.fault_mode.as_str(), "disk" | "cache") {
        let old = input.before_volume.ok_or("missing original volume")?;
        let new = input.after_volume.ok_or("missing recovered volume")?;
        if before == after
            || old.name != new.name
            || old.created.is_empty()
            || new.created.is_empty()
            || old.created == new.created
        {
            return Err("empty replacement did not create a new container and volume".into());
        }
    } else if before != after || input.before_volume.is_some() || input.after_volume.is_some() {
        return Err("retained-volume recovery replaced its container".into());
    }
    Ok(json!(true))
}
pub fn check(mode: &str, input: Value) -> Result<Value> {
    match mode {
        "fault-admit" => admit(serde_json::from_value(input)?),
        "fault-survivors" => survivors(serde_json::from_value(input)?),
        "fault-journal" => journal(serde_json::from_value(input)?),
        "fault-recovered" => recovered(serde_json::from_value(input)?),
        "fault-report" => report(serde_json::from_value(input)?),
        _ => Err("unknown Compose fault evidence mode".into()),
    }
}
