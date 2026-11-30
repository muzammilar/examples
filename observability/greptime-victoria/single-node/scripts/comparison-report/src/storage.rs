//! Validate matched service budgets and aggregate independent disk observations.
use crate::{invalid, io};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const PROJECT: &str = "obs-greptime-victoria-single";
const GIB: u64 = 1 << 30;

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(format!("Invalid storage evidence field {key}")))
}

fn count(value: &Value, key: &str) -> io::Result<u64> {
    value[key]
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid storage evidence counter {key}")))
}

fn roles(backend: &str) -> io::Result<&'static [&'static str]> {
    match backend {
        "greptime" => Ok(&["greptime"]),
        "victoria" => Ok(&["vmetrics", "vlogs"]),
        _ => Err(invalid("Unknown comparison backend")),
    }
}

fn volume_name(role: &str) -> io::Result<String> {
    if !["greptime", "vmetrics", "vlogs"].contains(&role) {
        return Err(invalid("Unknown backend data volume role"));
    }
    Ok(format!("{PROJECT}_{role}"))
}

fn data_mount(mounts: &Value, role: &str) -> io::Result<String> {
    let name = volume_name(role)?;
    let mut candidates = mounts
        .as_array()
        .ok_or_else(|| invalid("Missing backend mounts"))?
        .iter()
        .filter(|mount| {
            mount["Type"] == "volume"
                || mount["Destination"]
                    .as_str()
                    .is_some_and(|path| path == "/data" || path.starts_with("/data/"))
        });
    let Some(mount) = candidates.next() else {
        return Err(invalid("Missing backend data mount"));
    };
    if candidates.next().is_some()
        || mount["Type"] != "volume"
        || mount["Name"] != name
        || mount["Destination"] != "/data"
        || mount["RW"] != true
    {
        return Err(invalid("Unexpected backend data mount"));
    }
    Ok(name)
}

fn budget(backend: &str, backend_roles: &Value, retained: bool) -> io::Result<()> {
    let expected = roles(backend)?;
    let observed = backend_roles
        .as_object()
        .ok_or_else(|| invalid("Invalid backend resource roster"))?;
    if observed.len() != expected.len() {
        return Err(invalid("Incomplete backend resource roster"));
    }
    let mut ids = BTreeSet::new();
    for role in expected {
        let row = observed
            .get(*role)
            .ok_or_else(|| invalid("Foreign backend resource role"))?;
        let id = text(row, "id")?;
        let units = if *role == "greptime" { 4 } else { 2 };
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !ids.insert(id)
            || count(row, "memory_limit")? != units * GIB
            || count(row, "nano_cpus")? != units * 1_000_000_000
        {
            return Err(invalid(
                "Effective backend budget or process roster differs",
            ));
        }
        if !retained && (row["cpuset_cpus"] != "" || row["cpuset_mems"] != "") {
            return Err(invalid("Unexpected backend CPU or memory affinity"));
        }
        data_mount(&row["mounts"], role)?;
    }
    Ok(())
}

fn volumes(backend: &str, label: &str, capture: &Value, retained: bool) -> io::Result<Value> {
    let expected = roles(backend)?;
    let capture = capture
        .as_object()
        .ok_or_else(|| invalid("Invalid backend disk observation roster"))?;
    if capture.len() != expected.len() {
        return Err(invalid("Incomplete backend disk observation roster"));
    }
    let mut entries = serde_json::Map::new();
    let mut missing_capacity = Vec::new();
    let mut allocated = 0_u64;
    let mut logical = 0_u64;
    for role in expected {
        let observation = capture
            .get(*role)
            .ok_or_else(|| invalid("Foreign backend disk observation role"))?;
        let snapshot = &observation["snapshot"];
        if snapshot["event"] != "data-volume-snapshot" {
            return Err(invalid("Invalid disk snapshot"));
        }
        if let Some(filesystem) = snapshot.get("filesystem") {
            let total = count(filesystem, "filesystem_total_bytes")?;
            let available = count(filesystem, "filesystem_available_bytes")?;
            if total == 0 || available > total {
                return Err(invalid("Invalid disk capacity"));
            }
            text(filesystem, "filesystem_type")?;
            if label == "before-ingest" && available < 8 * GIB {
                return Err(invalid("Fewer than 8 GiB free before ingestion"));
            }
        } else if retained {
            missing_capacity.push(role);
        } else {
            return Err(invalid("Disk snapshot lacks a live capacity observation"));
        }
        count(snapshot, "regular_files")?;
        let name = volume_name(role)?;
        if observation["volume"] != name || snapshot.get("role").is_some() {
            return Err(invalid(
                "Disk snapshot belongs to a different volume or role",
            ));
        }
        allocated = allocated
            .checked_add(count(snapshot, "allocated_bytes")?)
            .ok_or_else(|| invalid("Allocated disk bytes overflow"))?;
        logical = logical
            .checked_add(count(snapshot, "logical_regular_file_bytes")?)
            .ok_or_else(|| invalid("Logical disk bytes overflow"))?;
        let mut row = snapshot.clone();
        row["role"] = json!(role);
        entries.insert(name, row);
    }
    let report = json!({
        "volumes": entries,
        "allocated_data_bytes": allocated,
        "logical_file_bytes": logical,
    });
    if retained {
        Ok(json!({"report": report, "missing_capacity_roles": missing_capacity}))
    } else {
        Ok(report)
    }
}

pub(super) fn check(request: &Value) -> io::Result<Value> {
    let mode = text(request, "mode")?;
    match mode {
        "budget" | "retained-budget" => {
            budget(
                text(request, "backend")?,
                &request["roles"],
                mode == "retained-budget",
            )?;
            Ok(Value::Null)
        }
        "data-mount" => Ok(json!(data_mount(
            &request["mounts"],
            text(request, "role")?
        )?)),
        "data-volume" => {
            let role = text(request, "role")?;
            let name = volume_name(role)?;
            let inspection = request["inspection"]
                .as_array()
                .filter(|rows| rows.len() == 1)
                .ok_or_else(|| invalid("Expected one volume inspection"))?;
            let volume = &inspection[0];
            let local_options = volume.get("Options").is_some_and(|options| {
                options.is_null() || options.as_object().is_some_and(|map| map.is_empty())
            });
            if volume["Name"] != name
                || volume["Driver"] != "local"
                || volume["Scope"] != "local"
                || !local_options
                || volume["Labels"]["com.docker.compose.project"] != PROJECT
                || volume["Labels"]["com.docker.compose.volume"] != role
            {
                return Err(invalid("Foreign data volume"));
            }
            Ok(Value::Null)
        }
        "disks" | "retained-disks" => volumes(
            text(request, "backend")?,
            text(request, "label")?,
            &request["capture"],
            mode == "retained-disks",
        ),
        _ => Err(invalid("Unknown storage evidence mode")),
    }
}
