//! Reconcile measured ingestion windows with their raw admission journals.
use super::{
    BACKENDS, SIGNALS, Timestamp, baseline, digest, directories, field, files, float, invalid, iso,
    name, optional, optional_dir, records, relative, required, required_bytes, stamp, status, text,
    uint, witness,
};
use chrono::Duration;
use serde_json::{Map, Value, json};
use std::{io, path::Path};

const WINDOW_SCOPE: &str = "Per-request samples from the fixed measurement window; 1000 records/request, not per-record visibility latency";

pub(super) fn latency(values: &mut [f64], measured: bool) -> Value {
    if values.is_empty() {
        return json!({"samples":0});
    }
    values.sort_unstable_by(f64::total_cmp);
    let count = values.len();
    // Match compensated Python sum over sorted samples.
    let (mut hi, mut lo) = (0.0_f64, 0.0_f64);
    for &value in values.iter() {
        let next = hi + value;
        lo += if hi.abs() >= value.abs() {
            (hi - next) + value
        } else {
            (value - next) + hi
        };
        hi = next;
    }
    let rank = |q: f64| values[((q * count as f64).ceil() as usize - 1).min(count - 1)];
    json!({"samples":count,"unit":"ms","mean":(hi+lo)/count as f64,"p50":rank(0.5),"p95":rank(0.95),"p99":rank(0.99),"p999":rank(0.999),"max":values[count-1],
        "qualification":if measured {WINDOW_SCOPE} else {"One finite-corpus diagnostic; not sustained/repeated performance qualification"}})
}

fn seconds(start: Timestamp, end: Timestamp) -> io::Result<f64> {
    let elapsed = (end - start)
        .num_microseconds()
        .ok_or_else(|| invalid("Measurement duration overflow"))?;
    if elapsed <= 0 {
        return Err(invalid("Measurement interval must have positive duration"));
    }
    Ok(elapsed as f64 / 1e6)
}

fn measured_window(configuration: &Value) -> io::Result<(Timestamp, Timestamp)> {
    let duration = |name| {
        let n = i64::try_from(uint(configuration, name)?).map_err(io::Error::other)?;
        Duration::try_seconds(n).ok_or_else(|| invalid("Invalid measurement duration"))
    };
    let start = stamp(text(configuration, "started_at")?)?;
    let low = start
        .checked_add_signed(duration("benchmark_warmup_s")?)
        .ok_or_else(|| invalid("Warmup timestamp overflow"))?;
    let high = low
        .checked_add_signed(duration("benchmark_measurement_s")?)
        .ok_or_else(|| invalid("Measurement timestamp overflow"))?;
    Ok((low, high))
}

pub(super) fn journal(
    path: &Path,
    data: &[u8],
    window: Option<(Timestamp, Timestamp)>,
) -> io::Result<Value> {
    let (mut raw, mut wire, mut accepted, mut unacknowledged, mut count) =
        (0_u64, 0_u64, 0_u64, 0, 0);
    let (mut http, mut encoding) = (Vec::new(), Vec::new());
    let add = |total: u64, n| {
        total
            .checked_add(n)
            .ok_or_else(|| invalid("Journal counter overflow"))
    };
    for row in records(path, data)? {
        if text(&row, "event")? != "response" {
            continue;
        }
        if let Some((low, high)) = window {
            let start = stamp(text(&row, "started_at")?)?;
            let end = stamp(text(&row, "ended_at")?)?;
            if end < start {
                return Err(invalid("Response ends before it starts"));
            }
            if start < low || end > high {
                continue;
            }
        }
        count += 1;
        raw = add(raw, uint(&row, "raw_bytes")?)?;
        wire = add(wire, uint(&row, "wire_bytes")?)?;
        if text(&row, "outcome")? == "accepted" {
            let records = uint(&row, "last_exclusive")?
                .checked_sub(uint(&row, "first")?)
                .ok_or_else(|| invalid("Invalid acknowledged sequence range"))?;
            accepted = add(accepted, records)?;
        } else {
            unacknowledged += 1;
        }
        http.push(float(&row, "http_ms")?);
        encoding.push(float(&row, "encoding_ms")?);
    }
    let mut report = json!({"accepted_records":accepted,"response_count":count,"unacknowledged_responses":unacknowledged,
        "http_request_ms":latency(&mut http,window.is_some()),"construction_encoding_ms":latency(&mut encoding,window.is_some()),
        "raw_encoded_bytes":raw,"wire_bytes":wire,"wire_ratio":(wire != 0).then(||raw as f64 / wire as f64),"history_sha256":digest(data)});
    if let Some((start, end)) = window {
        let duration = seconds(start, end)?;
        report["measurement_seconds"] = duration.into();
        report["accepted_records_per_second"] = (accepted as f64 / duration).into();
        report["measurement_start"] = iso(start).into();
        report["measurement_end"] = iso(end).into();
        if count == 0 {
            report["http_request_ms"]["qualification"] = WINDOW_SCOPE.into();
            report["construction_encoding_ms"]["qualification"] = WINDOW_SCOPE.into();
        }
    }
    Ok(report)
}

fn native_storage(root: &Path, path: &Path) -> io::Result<Value> {
    let mut snapshots = Map::new();
    const GAUGES: [&str; 6] = [
        "vl_uncompressed_data_size_bytes",
        "vl_compressed_data_size_bytes",
        "vl_data_size_bytes",
        "vl_storage_rows",
        "vm_data_size_bytes",
        "vm_rows",
    ];
    for source in files(path)? {
        let name = name(&source)?;
        if !name.contains("-native-") || !name.ends_with(".prom") {
            continue;
        }
        let data = required_bytes(&source)?;
        let data = std::str::from_utf8(&data).map_err(io::Error::other)?;
        let fields: Vec<_> = data
            .lines()
            .filter(|line| {
                GAUGES.iter().any(|gauge| {
                    line.strip_prefix(gauge)
                        .is_some_and(|rest| rest.starts_with(['{', ' ']))
                })
            })
            .collect();
        let storage = if name.starts_with("victoria-logs") {
            let (mut raw, mut compressed) = (0.0, 0.0);
            for field in &fields {
                for (metric, total) in [
                    ("vl_uncompressed_data_size_bytes", &mut raw),
                    ("vl_compressed_data_size_bytes", &mut compressed),
                ] {
                    let Some(value) = field
                        .strip_prefix(metric)
                        .and_then(|rest| rest.strip_prefix("{type=\"storage/"))
                        .and_then(|rest| {
                            rest.strip_prefix("small\"} ")
                                .or_else(|| rest.strip_prefix("big\"} "))
                        })
                    else {
                        continue;
                    };
                    if !value.is_empty()
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || b".eE+-".contains(&byte))
                    {
                        *total += value.parse::<f64>().map_err(io::Error::other)?;
                    }
                }
            }
            json!({"uncompressed":raw,"compressed":compressed,"uncompressed_to_compressed_ratio":(compressed != 0.0).then(||raw/compressed),
                "scope":"Native small+big data parts, excluding in-memory parts, indexdb, WAL and filesystem allocation; includes the seed and new data, not just the measured five-minute slice"})
        } else {
            json!({"state":"unavailable","reason":"No directly comparable raw/compressed storage-byte pair established from the inspected pinned native metrics; use separately scoped allocation snapshots."})
        };
        snapshots.insert(name.into(),json!({"evidence":relative(&source,root)?,"storage_gauges":fields,"on_disk_data_codec":storage}));
    }
    Ok(Value::Object(snapshots))
}

fn selected_files(path: &Path, prefix: &str, suffix: &str) -> io::Result<Map<String, Value>> {
    let mut selected = Map::new();
    for file in files(path)? {
        let name = name(&file)?;
        if name.starts_with(prefix) && name.ends_with(suffix) {
            selected.insert(name.into(), required(&file)?);
        }
    }
    Ok(selected)
}

fn verify_signal(
    root: &Path,
    directory: &Path,
    fixture: &Value,
    kind: &str,
    report: &Value,
    full: &Value,
) -> io::Result<()> {
    let signal = name(directory)?;
    let backend = name(
        directory
            .parent()
            .ok_or_else(|| invalid("Missing actor backend"))?,
    )?;
    let config = &report["configuration"];
    if config["fixture"] != *fixture || config["backend"] != backend || config["signal"] != signal {
        return Err(invalid(
            "Passed cell configuration differs from its fixture/actor",
        ));
    }
    if kind == "batch-screen" {
        let expected = if signal == "logs" {
            uint(fixture, "logs")?
        } else {
            uint(fixture, "series")?
                .checked_mul(uint(fixture, "points")?)
                .ok_or_else(|| invalid("Metric fixture overflow"))?
        };
        let proof = baseline::readback(directory)?;
        if full["accepted_records"] != expected
            || proof["backend"] != backend
            || proof["signal"] != signal
            || proof["event"] != "exact-readback"
            || proof["expected_records"] != expected
            || ["missing", "wrong", "duplicates"]
                .iter()
                .any(|key| proof[*key] != 0)
        {
            return Err(invalid("Passed batch cell lacks complete exact readback"));
        }
        return Ok(());
    }
    let completion = report["completion"]
        .as_array()
        .filter(|rows| rows.len() == 1)
        .ok_or_else(|| invalid("Passed measured cell lacks one completed actor"))?;
    let responses = uint(full, "response_count")?;
    let unacknowledged = uint(full, "unacknowledged_responses")?;
    if uint(&completion[0], "requests")? != responses
        || uint(&completion[0], "unacknowledged_requests")? != unacknowledged
        || uint(&completion[0], "accepted_requests")? != responses - unacknowledged
        || uint(full, "accepted_records")? == 0
    {
        return Err(invalid(
            "Passed measured actor completion disagrees with its journal",
        ));
    }
    let receipts = report["reconciliation"]
        .as_object()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| invalid("Passed measured cell lacks frozen readback"))?;
    for filename in receipts.keys() {
        let proof = witness::readback(
            root,
            relative(directory, root)?,
            relative(&directory.join(filename), root)?,
        )?;
        let result = &proof["result"];
        if proof["fixture"] != *fixture
            || proof["history_sha256"] != full["history_sha256"]
            || result["acknowledged_records"] != full["accepted_records"]
            || result["acknowledged_present"] != full["accepted_records"]
            || !result["missing_acknowledged_ids"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err(invalid(
                "Passed measured cell has unreconciled acknowledgements",
            ));
        }
    }
    Ok(())
}

pub(super) fn measurements(root: &Path, results: &Path) -> io::Result<(Vec<Value>, Vec<Value>)> {
    let (mut batches, mut measured) = (Vec::new(), Vec::new());
    for path in directories(&results.join("cases"))? {
        let Some(metadata) = optional(&path.join("case.json"))? else {
            continue;
        };
        let kind = text(&metadata, "kind")?;
        if !matches!(kind, "batch-screen" | "measured-baseline") {
            continue;
        }
        let fixture = super::fixture(&path, &metadata)?;
        let verdict = status(&path)?;
        let passed = field(&verdict, "passed")?
            .as_bool()
            .ok_or_else(|| invalid("Invalid measured cell status"))?;
        let source = required(&path.join("source-manifest.json"))?;
        if passed
            && !source
                .as_object()
                .is_some_and(|manifest| !manifest.is_empty())
        {
            return Err(invalid("Passed cell lacks its workload source manifest"));
        }
        let mut signals = Map::new();
        for backend in BACKENDS {
            let parent = path.join(backend);
            if !optional_dir(&parent)? {
                continue;
            }
            for signal in SIGNALS {
                let directory = parent.join(signal);
                if !optional_dir(&directory)? {
                    continue;
                }
                let history = directory.join("requests.jsonl");
                let Some(data) = super::read_bytes(&history)? else {
                    continue;
                };
                let config = required(&directory.join("configuration.json"))?;
                let window = if kind == "measured-baseline" {
                    Some(measured_window(&config)?)
                } else {
                    None
                };
                let mut report = journal(&history, &data, window)?;
                let actor_path = directory.join("actor.log");
                let actor = super::read_bytes(&actor_path)?
                    .map(|bytes| records(&actor_path, &bytes))
                    .transpose()?
                    .unwrap_or_default();
                report["configuration"] = config;
                report["native_pre_exit"] = json!(
                    actor
                        .iter()
                        .filter(|row| row["event"] == "native-cgroup-before-exit")
                        .collect::<Vec<_>>()
                );
                report["completion"] = json!(
                    actor
                        .iter()
                        .filter(|row| row["event"] == "live-completed")
                        .collect::<Vec<_>>()
                );
                report["reconciliation"] =
                    Value::Object(selected_files(&directory, "reconciliation-", ".json")?);
                if kind == "batch-screen" {
                    let push = directory.join("push.log");
                    let rows = records(&push, &required_bytes(&push)?)?;
                    report["admission"] = json!(
                        rows.into_iter()
                            .filter(|row| row["event"] == "admission-complete")
                            .collect::<Vec<_>>()
                    );
                }
                if passed {
                    let full = journal(&history, &data, None)?;
                    verify_signal(root, &directory, &fixture, kind, &report, &full)?;
                }
                signals.insert(format!("{backend}:{signal}"), report);
            }
        }
        if passed && signals.len() != BACKENDS.len() * SIGNALS.len() {
            return Err(invalid("Passed cell lacks the complete signal inventory"));
        }
        let native = |needle: &str| -> io::Result<Map<String, Value>> {
            let mut selected = Map::new();
            for file in files(&path)? {
                let filename = name(&file)?;
                if filename.contains(needle) && filename.ends_with(".json") {
                    selected.insert(filename.into(), required(&file)?);
                }
            }
            Ok(selected)
        };
        let target = if kind == "batch-screen" {
            &mut batches
        } else {
            &mut measured
        };
        target.push(
            json!({"case":metadata,"fixture":fixture,"status":verdict,"signals":signals,
            "workload_source_manifest":source,"native_backend_cgroups":native("-native-cgroup-")?,
            "native_storage":native_storage(root,&path)?,"disk_snapshots":native("-disk-")?}),
        );
    }
    Ok((batches, measured))
}

pub(super) fn teardowns(root: &Path, results: &Path, measured: &[Value]) -> io::Result<Vec<Value>> {
    let mut teardowns = Vec::new();
    for directory in directories(&results.join("teardowns"))? {
        let path = directory.join("status.json");
        let Some(data) = super::read_bytes(&path)? else {
            continue;
        };
        let value = super::parse(&path, &data)?;
        let Some(cases) = value.get("cases") else {
            continue;
        };
        let cases = cases
            .as_array()
            .ok_or_else(|| invalid("Invalid teardown case list"))?;
        if !measured
            .iter()
            .any(|cell| cases.contains(&cell["case"]["run"]))
        {
            continue;
        }
        let witnesses = field(&value, "witnesses")?
            .as_object()
            .ok_or_else(|| invalid("Invalid teardown witness map"))?;
        teardowns.push(json!({"evidence":relative(&path,root)?,"receipt_sha256":digest(&data),"verified":field(&value,"verified")?,
          "owned_resources_absent":field(&value,"owned_resources_absent")?,"cases":cases,"witness_count":witnesses.len(),
          "removed_workload_image_id":field(&value,"removed_workload_image_id")?}));
    }
    Ok(teardowns)
}
