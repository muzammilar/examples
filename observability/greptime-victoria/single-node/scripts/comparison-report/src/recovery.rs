//! Replay held failures and later witness recovery without changing the original verdicts.
use super::{
    BACKENDS, SIGNALS, Timestamp, cells, digest, directories, field, files, fixture, float,
    invalid, iso, name, optional, read_bytes, records, relative, required, required_bytes,
    resources, signal_directories, stamp, text, uint,
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io, path::Path};

fn readback(
    path: &Path,
    run: &str,
    backend: &str,
    signal: &str,
    history: &Value,
) -> io::Result<Value> {
    let mut value = required(path)?;
    if value["fixture"]["run"] != run || value["backend"] != backend || value["signal"] != signal {
        return Err(invalid(format!(
            "Foreign reconciliation receipt: {}",
            path.display()
        )));
    }
    if field(&value, "history_sha256")? != history {
        return Err(invalid(format!(
            "Reconciliation history changed: {}",
            path.display()
        )));
    }
    let result = value
        .get_mut("result")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("Invalid reconciliation result"))?;
    let ids = result
        .remove("missing_acknowledged_ids")
        .ok_or_else(|| invalid("Missing absent-ACK IDs"))?;
    let ids = ids
        .as_array()
        .ok_or_else(|| invalid("Invalid absent-ACK IDs"))?;
    let ids_text = ids
        .iter()
        .map(|id| {
            id.as_u64()
                .map(|id| id.to_string())
                .ok_or_else(|| invalid("Invalid missing acknowledged ID"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    // Older reports hashed Python's default JSON list spacing.
    let encoded = format!("[{}]", ids_text.join(", "));
    result.insert("missing_acknowledged_count".into(), ids.len().into());
    result.insert(
        "missing_id_first".into(),
        ids.first().cloned().unwrap_or(Value::Null),
    );
    result.insert(
        "missing_id_last".into(),
        ids.last().cloned().unwrap_or(Value::Null),
    );
    result.insert(
        "missing_ids_sha256".into(),
        digest(encoded.as_bytes()).into(),
    );
    Ok(value)
}

fn outage(case: &Path, backend: &str) -> io::Result<Option<(Timestamp, Timestamp)>> {
    let killed = optional(&case.join(format!("{backend}-killed.json")))?;
    let restarted = optional(&case.join(format!("{backend}-recovery.json")))?;
    let (Some(killed), Some(restarted)) = (killed, restarted) else {
        return Ok(None);
    };
    let low = stamp(text(field(&killed, "State")?, "FinishedAt")?)?;
    let high = stamp(text(&restarted, "started_at")?)?;
    if high < low {
        return Err(invalid("Restart receipt precedes process exit"));
    }
    Ok(Some((low, high)))
}

fn responses(
    path: &Path,
    body: &[u8],
    outage: Option<(Timestamp, Timestamp)>,
) -> io::Result<Value> {
    let (mut raw, mut wire, mut accepted, mut held_accepted, mut held_unaccepted) =
        (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
    let mut outcomes = BTreeMap::<String, u64>::new();
    let mut times = Vec::new();
    let add = |total: u64, count| {
        total
            .checked_add(count)
            .ok_or_else(|| invalid("Response counter overflow"))
    };
    for row in records(path, body)? {
        if text(&row, "event")? != "response" {
            continue;
        }
        let outcome = text(&row, "outcome")?;
        *outcomes.entry(outcome.into()).or_default() += 1;
        raw = add(raw, uint(&row, "raw_bytes")?)?;
        wire = add(wire, uint(&row, "wire_bytes")?)?;
        times.push(float(&row, "http_ms")?);
        let held = if let Some((low, high)) = outage {
            let ended = stamp(text(&row, "ended_at")?)?;
            low <= ended && ended < high
        } else {
            false
        };
        if outcome == "accepted" {
            let count = uint(&row, "last_exclusive")?
                .checked_sub(uint(&row, "first")?)
                .ok_or_else(|| invalid("Invalid acknowledged sequence range"))?;
            accepted = add(accepted, count)?;
            if held {
                held_accepted = add(held_accepted, count)?;
            }
        } else if held {
            held_unaccepted += 1;
        }
    }
    Ok(json!({
        "held_fault_observations": outage.map(|(low, high)| json!({
            "start": iso(low), "end": iso(high),
            "acknowledged_records_during_held_outage": held_accepted,
            "unacknowledged_responses_during_held_outage": held_unaccepted,
        })),
        "history_sha256": digest(body),
        "acknowledged_records": accepted,
        "response_outcomes": outcomes,
        "http_request_latency_diagnostic": cells::latency(&mut times, false),
        "wire_compression": { "raw_bytes": raw, "wire_bytes": wire,
            "ratio": (wire != 0).then(|| raw as f64 / wire as f64) },
    }))
}

fn readers(path: &Path, entry: &mut Value) -> io::Result<()> {
    let reads = records(path, &required_bytes(path)?)?;
    let mut times = Vec::new();
    let mut observed = BTreeMap::<&str, BTreeMap<String, u64>>::from([
        ("old", BTreeMap::new()),
        ("recent", BTreeMap::new()),
    ]);
    for read in &reads {
        times.push(float(read, "duration_ms")?);
        if let Some(rows) = observed.get_mut(text(read, "kind")?) {
            *rows.entry(text(read, "result")?.into()).or_default() += 1;
        }
    }
    entry["read_observations"] = json!(observed);
    entry["read_request_latency_diagnostic"] = cells::latency(&mut times, false);
    Ok(())
}

fn signals(case: &Path, run: &str) -> io::Result<Map<String, Value>> {
    let mut signals = Map::new();
    for (backend, signal, directory) in signal_directories(case)? {
        let path = directory.join("requests.jsonl");
        let Some(body) = read_bytes(&path)? else {
            continue;
        };
        let mut entry = responses(&path, &body, outage(case, backend)?)?;
        entry["configuration"] = required(&directory.join("configuration.json"))?;
        readers(&directory.join("reads.jsonl"), &mut entry)?;
        let mut reconciliations = Map::new();
        for path in files(&directory)? {
            let filename = name(&path)?;
            if filename.starts_with("reconciliation-") && filename.ends_with(".json") {
                reconciliations.insert(
                    filename.into(),
                    readback(&path, run, backend, signal, &entry["history_sha256"])?,
                );
            }
        }
        entry["reconciliations"] = reconciliations.into();
        let replay = directory.join("replay-first.log");
        let events = read_bytes(&replay)?
            .map(|data| records(&replay, &data))
            .transpose()?
            .unwrap_or_default();
        entry["replay"] = json!(
            events
                .into_iter()
                .filter(|row| row["event"] == "external-witness-replay")
                .collect::<Vec<_>>()
        );
        signals.insert(format!("{backend}:{signal}"), entry);
    }
    Ok(signals)
}

fn snapshots(
    case: &Path,
    directory: &Path,
    disks: &mut Map<String, Value>,
    cgroup: &mut Map<String, Value>,
) -> io::Result<()> {
    for path in files(directory)? {
        let kind = path.symlink_metadata()?.file_type();
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Unexpected linked recovery evidence: {}",
                path.display()
            )));
        }
        if kind.is_dir() {
            snapshots(case, &path, disks, cgroup)?;
            continue;
        }
        let filename = name(&path)?;
        if filename.ends_with(".json") {
            if filename.contains("-disk-") {
                disks.insert(relative(&path, case)?.into(), required(&path)?);
            }
            if filename.contains("-native-cgroup-") {
                cgroup.insert(relative(&path, case)?.into(), required(&path)?);
            }
        }
    }
    Ok(())
}

fn case_summary(case: &Path, metadata: Value) -> io::Result<Value> {
    let fixture = fixture(case, &metadata)?;
    let status = required(&case.join("status.json"))?;
    let passed = field(&status, "passed")?
        .as_bool()
        .ok_or_else(|| invalid("Invalid recovery status"))?;
    let mut recovery = Map::new();
    for path in files(case)? {
        let filename = name(&path)?;
        if filename.ends_with("-recovery.json") {
            recovery.insert(filename.trim_end_matches(".json").into(), required(&path)?);
        }
    }
    let (mut disks, mut native) = (Map::new(), Map::new());
    snapshots(case, case, &mut disks, &mut native)?;
    let failure = read_bytes(&case.join("failure.txt"))?
        .map(String::from_utf8)
        .transpose()
        .map_err(io::Error::other)?;
    let signals = signals(case, name(case)?)?;
    if passed {
        verify_pass(&signals)?;
    }
    Ok(json!({
        "case": metadata,
        "fixture": fixture,
        "status": status,
        "failure": failure,
        "signals": signals,
        "recovery_times": recovery,
        "data_snapshots": disks,
        "native_resources": native,
        "workload_source": required(&case.join("source-manifest.json"))?,
    }))
}

fn verify_pass(signals: &Map<String, Value>) -> io::Result<()> {
    for backend in BACKENDS {
        for signal in SIGNALS {
            let key = format!("{backend}:{signal}");
            let proven = signals.get(&key).is_some_and(|row| {
                let acknowledgements = &row["acknowledged_records"];
                acknowledgements.as_u64().is_some_and(|count| count > 0)
                    && row["reconciliations"].as_object().is_some_and(|receipts| {
                        receipts.values().any(|receipt| {
                            let result = &receipt["result"];
                            receipt["complete"] == true
                                && &result["acknowledged_records"] == acknowledgements
                                && &result["acknowledged_present"] == acknowledgements
                                && result["missing_acknowledged_count"] == 0
                                && result["unexpected_ids"]
                                    .as_array()
                                    .is_some_and(Vec::is_empty)
                        })
                    })
            });
            if !proven {
                return Err(invalid(format!(
                    "Passed recovery lacks reconciled acknowledgements for {key}"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn report(root: &Path, results: &Path, python: &str) -> io::Result<Value> {
    let mut cases = Vec::new();
    for directory in directories(&results.join("cases"))? {
        if let Some(metadata) = optional(&directory.join("case.json"))?
            && text(&metadata, "kind")? == "live-recovery"
        {
            cases.push(case_summary(&directory, metadata)?);
        }
    }
    let mut observed = Vec::new();
    for path in files(results)? {
        let filename = name(&path)?;
        if !filename.starts_with("resources-") || !filename.ends_with(".jsonl") {
            continue;
        }
        let header = resources::stream_header(&path)?;
        let command = field(&header, "command")?
            .as_array()
            .ok_or_else(|| invalid("Invalid resource command"))?;
        if [
            "live-case",
            "metrics-fault-case",
            "logs-fault-case",
            "witness-case",
        ]
        .iter()
        .any(|kind| command.iter().any(|arg| arg == *kind))
        {
            observed.push(resources::report(root, python, &path)?);
        }
    }
    Ok(json!({
        "scope": "Focused single-node live SIGKILL/retained-storage recovery diagnostics, not sustained performance qualification",
        "cases": cases,
        "observed_resource_windows": observed,
        "limits": [
            "Original failed status remains failed after an external witness replay.",
            "Victoria HTTP admission and Greptime synchronous WAL acknowledgements have different persistence contracts.",
            "Closed-loop writer includes 200ms think time; request latency is per batch, not per record.",
            "Five seconds is the recent-reader rotation diagnostic, not a universal visibility SLA.",
            "Resource windows include retained-history preflight and backend switches, not isolated per-engine cost.",
            "Wire gzip is not on-disk codec compression. Native codec ratio, physical device latency and unexposed disk IOPS are unavailable.",
            "One host and retained volumes do not test permanent disk/host loss or physical power failure.",
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_outage_uses_inclusive_kill_and_exclusive_restart() {
        let raw = br#"{"event":"response","outcome":"accepted","first":1,"last_exclusive":11,"http_ms":0.5,"raw_bytes":20,"wire_bytes":10,"ended_at":"2026-11-21T00:00:00Z"}
{"event":"response","outcome":"transport_error","http_ms":12.5,"raw_bytes":20,"wire_bytes":10,"ended_at":"2026-11-21T00:00:01Z"}
{"event":"response","outcome":"accepted","first":11,"last_exclusive":21,"http_ms":0.6,"raw_bytes":20,"wire_bytes":10,"ended_at":"2026-11-21T00:00:02Z"}"#;
        let held = Some((
            stamp("2026-11-21T00:00:00Z").unwrap(),
            stamp("2026-11-21T00:00:02Z").unwrap(),
        ));
        let result = responses(Path::new("requests.jsonl"), raw, held).unwrap();
        assert_eq!(result["acknowledged_records"], 20);
        assert_eq!(
            result["held_fault_observations"]["acknowledged_records_during_held_outage"],
            10
        );
        assert_eq!(
            result["held_fault_observations"]["unacknowledged_responses_during_held_outage"],
            1
        );
    }
}
