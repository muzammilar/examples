//! Replay driver and healthy controls, preserving failed attempts and capture order.
use super::{
    BACKENDS, SIGNALS, cells, directories, field, files, fixture, invalid, name, optional,
    read_bytes, records, relative, required, required_bytes, resources, signal_directories, text,
    uint,
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

fn modified_ns(path: &Path) -> io::Result<u128> {
    fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_nanos())
        .map_err(io::Error::other)
}

fn readback(directory: &Path) -> io::Result<Value> {
    let mut checks = Vec::new();
    for path in files(directory)? {
        let filename = name(&path)?;
        if let Some(attempt) = filename
            .strip_prefix("verify-")
            .and_then(|name| name.strip_suffix(".log"))
        {
            let sequence: u64 = attempt
                .split('-')
                .next()
                .unwrap_or_default()
                .parse()
                .map_err(io::Error::other)?;
            checks.push((sequence, path));
        }
    }
    checks.sort();
    let mut last = json!({"state": "not passed in this attempt"});
    for (_, path) in checks {
        for event in records(&path, &required_bytes(&path)?)? {
            if event["event"] == "exact-readback" {
                last = event;
            }
        }
    }
    Ok(last)
}

fn signals(root: &Path, case: &Path) -> io::Result<Map<String, Value>> {
    let mut signals = Map::new();
    for (backend, signal, directory) in signal_directories(case)? {
        let path = directory.join("requests.jsonl");
        let Some(body) = read_bytes(&path)? else {
            continue;
        };
        let journal = cells::journal(&path, &body, None)?;
        let push = directory.join("push.log");
        let publication = records(&push, &required_bytes(&push)?)?;
        signals.insert(format!("{backend}:{signal}"), json!({
            "configuration": required(&directory.join("configuration.json"))?,
            "request_responses": journal["response_count"],
            "accepted_records": journal["accepted_records"],
            "unaccepted_responses": journal["unacknowledged_responses"],
            "http_latency": journal["http_request_ms"],
            "request_construction_encoding_latency": journal["construction_encoding_ms"],
            "raw_encoded_bytes": journal["raw_encoded_bytes"],
            "wire_bytes": journal["wire_bytes"],
            "wire_compression_ratio": journal["wire_ratio"],
            "last_exact_readback": readback(&directory)?,
            "admission": publication.into_iter().filter(|r| r["event"] == "admission-complete").collect::<Vec<_>>(),
            "evidence": relative(&directory, root)?,
        }));
    }
    Ok(signals)
}

fn verify_pass(signals: &Map<String, Value>, fixture: &Value) -> io::Result<()> {
    let metrics = uint(fixture, "series")?
        .checked_mul(uint(fixture, "points")?)
        .ok_or_else(|| invalid("Invalid metric fixture size"))?;
    let logs = uint(fixture, "logs")?;
    for backend in BACKENDS {
        for (signal, expected) in SIGNALS.into_iter().zip([metrics, logs]) {
            let key = format!("{backend}:{signal}");
            let valid = signals.get(&key).is_some_and(|row| {
                let proof = &row["last_exact_readback"];
                row["accepted_records"] == expected
                    && proof["backend"] == backend
                    && proof["signal"] == signal
                    && proof["event"] == "exact-readback"
                    && proof["expected_records"] == expected
                    && ["missing", "wrong", "duplicates"]
                        .into_iter()
                        .all(|field| proof[field] == 0)
            });
            if !valid {
                return Err(invalid(format!(
                    "Passed baseline lacks exact readback for {key}"
                )));
            }
        }
    }
    Ok(())
}

struct Control {
    case_ns: u128,
    status: PathBuf,
    passed: bool,
}

fn baseline_cases(
    root: &Path,
    results: &Path,
) -> io::Result<(Vec<Value>, BTreeMap<String, Control>)> {
    let mut candidates = Vec::new();
    for directory in directories(&results.join("cases"))? {
        let path = directory.join("case.json");
        let Some(metadata) = optional(&path)? else {
            continue;
        };
        if matches!(
            text(&metadata, "kind")?,
            "driver-control" | "healthy-common-otlp" | "healthy-native"
        ) {
            candidates.push((modified_ns(&path)?, directory, metadata));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut cases = Vec::new();
    let mut controls = BTreeMap::new();
    for (case_ns, directory, metadata) in candidates {
        let fixture = fixture(&directory, &metadata)?;
        let status = directory.join("status.json");
        let verdict =
            optional(&status)?.unwrap_or_else(|| json!({"passed": false, "state": "incomplete"}));
        let passed = field(&verdict, "passed")?
            .as_bool()
            .ok_or_else(|| invalid("Invalid baseline status"))?;
        if uint(&fixture, "series")?.checked_mul(uint(&fixture, "points")?) == Some(1_000_000)
            && uint(&fixture, "logs")? == 1_000_000
        {
            let protocol = match metadata.get("protocol") {
                None => "otlp",
                Some(protocol) => protocol
                    .as_str()
                    .ok_or_else(|| invalid("Invalid baseline protocol"))?,
            };
            controls.insert(
                protocol.into(),
                Control {
                    case_ns,
                    status,
                    passed,
                },
            );
        }
        let mut disks = Map::new();
        for path in files(&directory)? {
            let filename = name(&path)?;
            if filename.contains("-disk-") && filename.ends_with(".json") {
                disks.insert(filename.into(), required(&path)?);
            }
        }
        let signals = signals(root, &directory)?;
        if passed {
            verify_pass(&signals, &fixture)?;
        }
        cases.push(json!({
            "case": metadata,
            "fixture": fixture,
            "status": verdict,
            "signals": signals,
            "executed_workload_source": optional(&directory.join("source-manifest.json"))?,
            "data_snapshots": disks,
        }));
    }
    Ok((cases, controls))
}

fn resource_windows(
    root: &Path,
    results: &Path,
    python: &str,
    controls: &BTreeMap<String, Control>,
) -> io::Result<Vec<Value>> {
    if controls.len() != 2
        || ["otlp", "native"]
            .into_iter()
            .any(|protocol| !controls.get(protocol).is_some_and(|cell| cell.passed))
    {
        return Err(invalid(
            "Latest million-record controls must pass for both protocols",
        ));
    }
    let mut streams = Vec::new();
    for path in files(results)? {
        let filename = name(&path)?;
        if !filename.starts_with("resources-") || !filename.ends_with(".jsonl") {
            continue;
        }
        let run = uint(&resources::stream_header(&path)?, "run_id")?;
        if filename != format!("resources-{run}.jsonl") {
            return Err(invalid(format!(
                "Resource filename differs from its run ID: {}",
                path.display()
            )));
        }
        streams.push((u128::from(run), modified_ns(&path)?, path));
    }
    let mut windows = Vec::new();
    for protocol in ["otlp", "native"] {
        let selected = &controls[protocol];
        let status_ns = modified_ns(&selected.status)?;
        let (_, _, path) = streams
            .iter()
            .filter(|(run, modified, _)| {
                *run <= selected.case_ns && *modified + 5_000_000_000 >= status_ns
            })
            .max_by_key(|(run, _, _)| *run)
            .ok_or_else(|| invalid(format!("Missing observed resource coverage for {protocol}")))?;
        windows.push(json!({
            "protocol": protocol,
            "scope": "Entire Make invocation including retained-data preflight, backend transitions, ingestion and full readback; not isolated per-backend performance cost",
            "summary": resources::report(root, python, path)?,
        }));
    }
    Ok(windows)
}

pub(super) fn report(root: &Path, results: &Path, python: &str) -> io::Result<Value> {
    let (cases, controls) = baseline_cases(root, results)?;
    let mut teardowns = Vec::new();
    for directory in directories(&results.join("teardowns"))? {
        if let Some(status) = optional(&directory.join("status.json"))? {
            teardowns.push(status);
        }
    }
    Ok(json!({
        "scope": "Pass 1 driver/healthy ingestion and lifecycle controls only; no performance/recovery winner",
        "hardware": required(&results.join("docker-environment.json"))?,
        "hardware_augmentation": optional(&results.join("hardware-augmentation.json"))?.unwrap_or_else(|| json!({"host_cpu_model":"unavailable"})),
        "backend_budget": {
            "cpu": 4,
            "memory_bytes": 4 * (1_u64 << 30),
            "greptime": {"cpu":4, "memory_bytes":4 * (1_u64 << 30)},
            "victoria_each_of_two": {"cpu":2, "memory_bytes":2 * (1_u64 << 30)},
        },
        "cases": cases,
        "resource_windows": resource_windows(root, results, python, &controls)?,
        "verified_teardowns": teardowns,
        "findings": [
            "VictoriaMetrics adds scope.name and maps omitted scope.version to unknown. Initial strict metadata expectations failed; corrected independent readback verified already accepted data before another corpus was emitted.",
            "The first native driver status description inherited an OTLP template. Its case/configuration protocol is native; classify by the executed configuration and source manifest, not that descriptive template.",
            "Native JSON logs use different framing: a JSON array through the checked-in Greptime pipeline and NDJSON through VictoriaLogs. Bodies/timestamps are the same logical input; Remote Write uses official Prometheus protobufs and Snappy.",
            "Synchronous Greptime WAL and periodically flushed Victoria buffers are different acknowledgement/durability contracts. Healthy visibility and graceful-stop preservation do not qualify abrupt-crash durability.",
        ],
        "measurement_limits": [
            "These finite-corpus runs were not the repeated five-minute performance cells. No throughput, resource-efficiency, codec or durability winner is qualified.",
            "Dataset construction/encoding scope changed while building the controls; old OTLP encoding time excludes corpus-object construction. Source manifests preserve that difference. API round trips and whole-loop diagnostics remain separate.",
            "All batch-1000 latency samples are request latencies, not measured single-record-operation latencies. Batch-size screens, cold/warm analytical queries and repeated trials remain pending.",
            "Disk snapshots include cumulative owned generation state, WAL/indexes/metadata and prior controls; differing prior attempts and compaction state prevent normalized cross-backend storage conclusions. Images/overlay/engine logs and raw host evidence are excluded.",
            "Wire compression is measured from raw encoded/wire request bytes. Native on-disk codec uncompressed/compressed byte ratios are not collected; do not equate volume allocation or protocol ratios with a native codec ratio.",
            "Docker samples may miss short-lived tools; native pre-exit cgroup records are retained in tool logs. Missing disk IOPS/device latency/queue depth are unavailable, not zero. Host controller/observer overhead is outside container CPU counters.",
            "First-generation setup predates its resource observer. Early inherited phase labels were later made explicit/atomic. Aggregate test-window counters are diagnostic, not accurate startup/phase performance attribution.",
        ],
        "next": [
            "live generator/reader during abrupt process loss with ACK/ambiguity/loss reconciliation",
            "matched sustained and repeated batch/native comparisons after recovery gates",
            "engine-cold/warm query oracles and timing",
            "comparable cluster contract/topology profile",
            "three-signal and shared incident-stack comparisons",
        ],
    }))
}
