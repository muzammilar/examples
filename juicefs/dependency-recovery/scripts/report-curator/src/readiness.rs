//! Admission checks for live mount, cold-read and dependency recovery evidence.
use super::{field, invalid, string};
use chrono::DateTime;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};

const FUSE_SUPER_MAGIC: u64 = 0x65735546;
const TRANSIENT: [&str; 5] = [
    "Input/output error",
    "Connection timed out",
    "Connection reset",
    "Connection refused",
    "Resource temporarily unavailable",
];

fn durability(raw: &str) -> io::Result<Value> {
    let row: Vec<_> = raw.trim().split('|').collect();
    if row.len() != 4
        || raw.trim().contains(['\n', '\r'])
        || !row[0].starts_with("PostgreSQL ")
        || row[1..] != ["on", "on", "on"]
    {
        return Err(invalid(
            "Metadata durability changed or output is incomplete",
        ));
    }
    Ok(Value::Null)
}

fn mounts(devices: &Value) -> io::Result<Value> {
    let devices = devices
        .as_object()
        .ok_or_else(|| invalid("Expected FUSE device bindings"))?;
    let expected = ["files-writer", "files-reader"];
    if expected.iter().any(|role| !devices.contains_key(*role))
        || devices
            .keys()
            .any(|role| !expected.contains(&role.as_str()) && role != "cold-reader")
    {
        return Err(invalid("Incomplete or unknown FUSE mount roles"));
    }
    let mut ids = BTreeSet::new();
    for device in devices.values() {
        if !device.as_u64().is_some_and(|id| id != 0 && ids.insert(id)) {
            return Err(invalid("Expected distinct FUSE superblocks"));
        }
    }
    Ok(Value::Null)
}

fn cold(request: &Value) -> io::Result<Value> {
    let rows = field(request, "rows")?
        .as_array()
        .ok_or_else(|| invalid("Expected cold-reader events"))?;
    let status = field(request, "exit_code")?
        .as_i64()
        .ok_or_else(|| invalid("Cold-reader exit status is unavailable"))?;
    let run = string(request, "run")?;
    let expected = field(request, "expected_acks")?
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("Missing nonempty cold-read baseline"))?;
    let bytes = field(request, "expected_bytes")?
        .as_u64()
        .filter(|n| (1..=1_048_576).contains(n))
        .ok_or_else(|| invalid("Missing cold-read payload size"))?;
    let mut mount = false;
    let mut terminal = None;
    let mut bodies = BTreeSet::new();
    for row in rows {
        match string(row, "event")? {
            "mount_verified" => {
                if mount || field(row, "f_type")?.as_u64() != Some(FUSE_SUPER_MAGIC) {
                    return Err(invalid("Cold read did not observe one FUSE mount"));
                }
                mount = true;
            }
            event @ ("verified" | "fatal") => {
                if !mount || terminal.replace((event, row)).is_some() {
                    return Err(invalid(
                        "Cold read has contradictory or unfenced terminal evidence",
                    ));
                }
            }
            "body_read" => {
                let distinct = field(row, "sequence")?
                    .as_u64()
                    .is_some_and(|sequence| sequence < expected && bodies.insert(sequence));
                if !mount
                    || terminal.is_some()
                    || string(row, "run")? != run
                    || field(row, "bytes")?.as_u64() != Some(bytes)
                    || !distinct
                {
                    return Err(invalid(
                        "Cold reader returned a duplicate or foreign body witness",
                    ));
                }
            }
            _ => (),
        }
    }
    let Some((event, result)) = terminal else {
        return Err(invalid("Cold read has no terminal body evidence"));
    };
    if event == "verified" {
        if request
            .get("restored_at")
            .is_some_and(|value| !value.is_null())
        {
            let started = timestamp(request, "restored_at")?.timestamp_millis();
            if !field(result, "utc_ms")?
                .as_i64()
                .is_some_and(|seen| seen > started)
            {
                return Err(invalid(
                    "Cold read completed before the proven dependency restart",
                ));
            }
        }
        if status == 0
            && string(result, "run")? == run
            && field(result, "acks")?.as_u64() == Some(expected)
            && field(result, "missing_ack")?.as_u64() == Some(0)
            && field(result, "wrong")?.as_u64() == Some(0)
            && bodies.len() as u64 == expected
        {
            return Ok(json!(true));
        }
        return Err(invalid(
            "Cold reader did not verify the entire expected corpus",
        ));
    }
    let error = string(result, "error")?;
    if status == 1 && TRANSIENT.iter().any(|message| error.contains(message)) {
        return Ok(json!(false));
    }
    Err(invalid(
        "Cold reader had an unexpected or wrong-body failure",
    ))
}

fn timestamp(value: &Value, name: &str) -> io::Result<chrono::DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(string(value, name)?).map_err(io::Error::other)
}

fn killed(before: &Value, stopped: &Value) -> io::Result<chrono::DateTime<chrono::FixedOffset>> {
    let start = timestamp(before, "StartedAt")?;
    let finished = timestamp(stopped, "FinishedAt")?;
    if field(stopped, "Running")?.as_bool() != Some(false)
        || field(stopped, "ExitCode")?.as_i64() != Some(137)
        || field(stopped, "OOMKilled")?.as_bool() != Some(false)
        || timestamp(stopped, "StartedAt")? != start
        || finished <= start
    {
        return Err(invalid("Dependency crash not proven"));
    }
    Ok(finished)
}

fn dependency(request: &Value) -> io::Result<Value> {
    let original = field(request, "before")?;
    let changed = field(request, "after")?;
    let before = field(original, "State")?;
    let after = field(changed, "State")?;
    if string(original, "Id")? != string(changed, "Id")?
        || field(before, "Running")?.as_bool() != Some(true)
    {
        return Err(invalid(
            "Dependency observation changed its container identity",
        ));
    }
    if string(request, "mode")? == "crash" {
        killed(before, after)?;
    } else {
        let receipt = field(request, "killed")?;
        let stopped = killed(before, field(receipt, "State")?)?;
        if string(receipt, "Id")? != string(original, "Id")?
            || field(after, "Running")?.as_bool() != Some(true)
            || after["Health"]["Status"].as_str() != Some("healthy")
            || timestamp(after, "StartedAt")? <= stopped
        {
            return Err(invalid("Dependency restart not proven"));
        }
    }
    Ok(Value::Null)
}

pub(super) fn check(request: &Value) -> io::Result<Value> {
    match string(request, "mode")? {
        "settings" => durability(string(request, "native")?),
        "mounts" => mounts(field(request, "devices")?),
        "cold" => cold(request),
        "crash" | "restart" => dependency(request),
        _ => Err(invalid("Unknown recovery evidence check")),
    }
}
