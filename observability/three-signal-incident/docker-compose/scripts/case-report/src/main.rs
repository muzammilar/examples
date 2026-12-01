//! Read frozen incident evidence without contacting any of the three backends.
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::Path,
};

mod observation;
mod retained;

const BACKENDS: [&str; 3] = ["greptime", "victoria", "grafana"];
const SIGNALS: [&str; 3] = ["metrics", "logs", "traces"];
const INPUT_LIMIT: usize = 16 * 1024 * 1024;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason.into())
}

fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Expected an unlinked directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn input(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => {}
        Ok(_) => {
            return Err(invalid(format!(
                "Expected a regular receipt: {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut data = Vec::new();
    File::open(path)?
        .take((INPUT_LIMIT + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > INPUT_LIMIT {
        return Err(invalid(format!(
            "Oversized saved receipt: {}",
            path.display()
        )));
    }
    Ok(Some(data))
}

fn parse<T: DeserializeOwned>(data: &[u8], path: &Path) -> io::Result<T> {
    serde_json::from_slice(data).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn receipt(path: &Path) -> io::Result<Option<Value>> {
    input(path)?.map(|data| parse(&data, path)).transpose()
}

fn required(path: &Path) -> io::Result<Value> {
    receipt(path)?.ok_or_else(|| invalid(format!("Missing saved receipt: {}", path.display())))
}

fn rows<T: DeserializeOwned>(path: &Path, expected_hash: Option<&str>) -> io::Result<Vec<T>> {
    let Some(data) = input(path)? else {
        if expected_hash.is_some() {
            return Err(invalid(format!(
                "Missing fenced history: {}",
                path.display()
            )));
        }
        return Ok(Vec::new());
    };
    if let Some(expected) = expected_hash
        && expected != format!("{:x}", Sha256::digest(&data))
    {
        return Err(invalid(format!(
            "Fenced history SHA256 mismatch: {}",
            path.display()
        )));
    }
    data.split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(|line| parse(line, path))
        .collect()
}

fn fields<const N: usize>(
    source: &Value,
    names: [(&str, &str); N],
) -> io::Result<Map<String, Value>> {
    names
        .into_iter()
        .map(|(original, output)| {
            let value = source
                .get(original)
                .ok_or_else(|| invalid(format!("Missing saved field {original}")))?;
            Ok((output.to_owned(), value.clone()))
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Request {
    Response {
        raw_bytes: u64,
        wire_bytes: u64,
        outcome: String,
        http_ms: Option<f64>,
    },
    #[serde(other)]
    Other,
}

fn signal_report(path: &Path, expected_hash: Option<&str>) -> io::Result<Value> {
    let mut latencies = Vec::new();
    let mut outcomes = BTreeMap::new();
    let (mut raw, mut wire, mut count) = (0_u64, 0_u64, 0);
    for row in rows(path, expected_hash)? {
        let Request::Response {
            raw_bytes,
            wire_bytes,
            outcome,
            http_ms,
        } = row
        else {
            continue;
        };
        count += 1;
        raw = raw
            .checked_add(raw_bytes)
            .ok_or_else(|| invalid("Raw-byte total overflow"))?;
        wire = wire
            .checked_add(wire_bytes)
            .ok_or_else(|| invalid("Wire-byte total overflow"))?;
        *outcomes.entry(outcome).or_insert(0) += 1;
        latencies.extend(http_ms);
    }
    latencies.sort_unstable_by(f64::total_cmp);
    let quantiles: BTreeMap<_, _> = [
        ("p50", 0.5),
        ("p95", 0.95),
        ("p99", 0.99),
        ("p99_9", 0.999),
        ("max", 1.0),
    ]
    .into_iter()
    .map(|(label, fraction)| {
        let rank = (fraction * latencies.len() as f64).ceil() as usize;
        (label, rank.checked_sub(1).map(|index| latencies[index]))
    })
    .collect();
    Ok(json!({
        "requests": count, "outcomes": outcomes,
        "source_protobuf_bytes": raw, "source_gzip_bytes": wire,
        "wire_compression_ratio": (wire != 0).then(|| raw as f64 / wire as f64),
        "request_http_latency_ms": quantiles,
    }))
}

#[derive(Deserialize)]
struct ReadEvent {
    signal: String,
    kind: String,
    result: String,
    sampled_ack_age_ms: Option<f64>,
}

fn read_report(path: &Path) -> io::Result<(Value, Value)> {
    let mut outcomes = BTreeMap::new();
    let mut ages: BTreeMap<_, Vec<f64>> = SIGNALS
        .into_iter()
        .map(|signal| (signal, Vec::new()))
        .collect();
    for row in rows(path, None)? {
        let row: ReadEvent = row;
        *outcomes
            .entry(format!("{}:{}:{}", row.signal, row.kind, row.result))
            .or_insert(0) += 1;
        if row.kind == "recent"
            && matches!(row.result.as_str(), "visible" | "fidelity-mismatch")
            && let Some(ages) = ages.get_mut(row.signal.as_str())
        {
            ages.push(
                row.sampled_ack_age_ms
                    .ok_or_else(|| invalid("Missing sampled ACK age"))?,
            );
        }
    }
    let ranges: BTreeMap<_, _> = ages.into_iter().map(|(signal, ages)| (
        signal,
        json!({"samples": ages.len(), "min": ages.iter().copied().reduce(f64::min), "max": ages.iter().copied().reduce(f64::max)}),
    )).collect();
    Ok((json!(outcomes), json!(ranges)))
}

fn readbacks(root: &Path, backend: &Path) -> io::Result<Vec<Value>> {
    let mut paths = Vec::new();
    for child in fs::read_dir(backend)? {
        let child = child?;
        let kind = child.file_type()?;
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Linked backend evidence: {}",
                child.path().display()
            )));
        }
        if !kind.is_dir() {
            continue;
        }
        for entry in fs::read_dir(child.path())? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("readback-") && name.ends_with(".json"))
            {
                paths.push(entry.path());
            }
        }
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            let relative = relative
                .to_str()
                .ok_or_else(|| invalid("Readback path must be UTF-8"))?;
            Ok(json!({"path": relative, "report": required(&path)?}))
        })
        .collect()
}

fn fenced_histories(fence: &Value) -> io::Result<Option<&Map<String, Value>>> {
    let fence = fence
        .as_object()
        .ok_or_else(|| invalid("Expected a fence object"))?;
    match fence.get("actors_stopped") {
        None | Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => {}
        Some(_) => return Err(invalid("Expected a boolean fence stop flag")),
    }
    let Some(histories) = fence.get("histories") else {
        return Ok(None);
    };
    let histories = histories
        .as_object()
        .ok_or_else(|| invalid("Expected a fenced history map"))?;
    if histories.len() != SIGNALS.len()
        || !SIGNALS.iter().all(|signal| {
            histories
                .get(*signal)
                .and_then(Value::as_str)
                .is_some_and(|hash| {
                    hash.len() == 64
                        && hash
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
        })
    {
        return Err(invalid(
            "Fenced histories must name each signal with a SHA256",
        ));
    }
    Ok(Some(histories))
}

fn backend_report(root: &Path, case: &Path, name: &str) -> io::Result<Option<Value>> {
    let backend = case.join(name);
    if !directory(&backend)? {
        return Ok(None);
    }
    let Some(fence) = receipt(&backend.join("fenced.json"))? else {
        return Ok(None);
    };
    let histories = fenced_histories(&fence)?;

    let mut signals = Map::new();
    for signal in SIGNALS {
        let signal_dir = backend.join(signal);
        directory(&signal_dir)?;
        signals.insert(
            signal.into(),
            signal_report(
                &signal_dir.join("requests.jsonl"),
                histories
                    .and_then(|map| map.get(signal))
                    .and_then(Value::as_str),
            )?,
        );
    }
    let mut storage = Map::new();
    for label in ["before-ingest", "after-actors"] {
        if let Some(receipt) = receipt(&case.join(format!("{name}-disk-{label}.json")))? {
            let mut size = fields(
                &receipt,
                [
                    ("allocated_data_bytes", "allocated_data_bytes"),
                    ("logical_file_bytes", "logical_file_bytes"),
                ],
            )?;
            size.insert("scope".into(), json!("Includes retained prior fixtures; point snapshot, not transient peak or codec compression"));
            storage.insert(label.into(), Value::Object(size));
        }
    }
    let reader = backend.join("reader");
    directory(&reader)?;
    let (reads, ages) = read_report(&reader.join("reads.jsonl"))?;
    let mut report = json!({
        "fence": fence,
        "publication": rows::<Value>(&backend.join("incident-publisher.log"), None)?,
        "signals": signals, "storage": storage,
        "live_read_outcomes": reads, "visible_recent_ack_age_ms": ages,
        "frozen_readbacks": readbacks(root, &backend)?,
    });
    if let Some(fault) = receipt(&case.join(format!("{name}-collector-killed.json")))? {
        report["collector_fault"] = Value::Object(fields(
            &fault,
            [
                ("Id", "id"),
                ("Image", "image"),
                ("State", "state"),
                ("Mounts", "mounts"),
            ],
        )?);
    }
    if let Some(recovery) = receipt(&case.join(format!("{name}-collector-recovery.json")))? {
        report["collector_recovery"] = recovery;
    }
    Ok(Some(report))
}

fn summarize(root: &Path, id: &str) -> io::Result<Value> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(
            "Expected a 32-character lowercase hexadecimal case ID",
        ));
    }
    let results = root.join("results");
    let cases = results.join("cases");
    let case = cases.join(id);
    for path in [&results, &cases, &case] {
        if !directory(path)? {
            return Err(invalid(format!(
                "Missing saved case directory: {}",
                path.display()
            )));
        }
    }
    let case_header = required(&case.join("case.json"))?;
    let fixture = required(&case.join("fixture.json"))?;
    let mut backends = Map::new();
    for name in BACKENDS {
        if let Some(report) = backend_report(root, &case, name)? {
            backends.insert(name.into(), report);
        }
    }
    Ok(json!({
        "case": case_header, "fixture": fixture,
        "scope": "Paced functional/recovery diagnostics, not repeated capacity benchmarks",
        "backends": backends,
        "limitations": [
            "Request latencies include collector admission, not backend durable commit or individual-record latency.",
            "Empirical p99.9 from 1,000 requests is near the observed maximum, not established long-tail behavior.",
            "Wire gzip ratio is not on-disk codec compression.",
            "Recent read observations sample selected ACKs; they are not a complete visibility-latency distribution.",
            "Use accompanying resource summaries and volume snapshots for CPU, memory, disk I/O, storage and network; missing device metrics remain unavailable.",
        ],
    }))
}

fn main() -> io::Result<()> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    if arguments == ["--source-sha256"] {
        println!("{}", env!("RETAINED_SOURCE_SHA256"));
        return Ok(());
    }
    let report = if let [flag, mode, root] = arguments.as_slice()
        && flag == "--retained"
    {
        let mut raw = Vec::new();
        io::stdin()
            .take((INPUT_LIMIT + 1) as u64)
            .read_to_end(&mut raw)?;
        if raw.len() > INPUT_LIMIT {
            return Err(invalid("Oversized retained request"));
        }
        let mode = mode.to_str().ok_or_else(|| invalid("Non-UTF8 operation"))?;
        let request: Value = serde_json::from_slice(&raw).map_err(io::Error::other)?;
        if mode == "resource-window" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Window {
                path: std::path::PathBuf,
                phase_prefix: Option<String>,
            }
            let window: Window = serde_json::from_value(request).map_err(io::Error::other)?;
            observation::summarize(
                Path::new(root),
                &window.path,
                window.phase_prefix.as_deref(),
            )?
        } else {
            retained::run(Path::new(root), mode, request)?
        }
    } else if let [case] = arguments.as_slice() {
        summarize(
            &env::current_dir()?,
            case.to_str()
                .ok_or_else(|| invalid("Case ID must be UTF-8"))?,
        )?
    } else {
        return Err(invalid(
            "Usage: three-signal-case-report CASE | --retained MODE ROOT",
        ));
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &report).map_err(io::Error::other)?;
    writeln!(output)
}

#[cfg(test)]
mod tests;
