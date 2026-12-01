//! Render a saved incident case to stdout. Qualification artifacts remain immutable.
mod bootstrap;
mod bootstrap_command;
mod evidence;
mod kind_identity;
mod phases;
mod resources;
mod signoz_bootstrap;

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

const SIGNALS: [&str; 3] = ["metrics", "logs", "traces"];
const LIMIT: u64 = 32 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn optional_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Expected an unlinked directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(invalid(format!(
                "Expected a regular evidence file: {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid(format!(
            "Oversized saved evidence: {}",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

fn parse<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn optional(path: &Path) -> io::Result<Option<Value>> {
    bytes(path)?.map(|bytes| parse(path, &bytes)).transpose()
}

fn required(path: &Path) -> io::Result<Value> {
    optional(path)?.ok_or_else(|| invalid(format!("Missing saved evidence: {}", path.display())))
}

fn rows<T: DeserializeOwned>(path: &Path) -> io::Result<Option<Vec<T>>> {
    let Some(bytes) = bytes(path)? else {
        return Ok(None);
    };
    bytes
        .strip_suffix(b"\n")
        .unwrap_or(&bytes)
        .split(|value| *value == b'\n')
        .filter(|_| !bytes.is_empty())
        .map(|row| parse(path, row))
        .collect::<io::Result<Vec<_>>>()
        .map(Some)
}

fn quantiles(values: &mut [f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_unstable_by(f64::total_cmp);
    let count = values.len();
    let (mut sum, mut correction) = (0.0_f64, 0.0);
    // The Python reference sums the sorted samples with compensated summation.
    for &value in values.iter() {
        let next = sum + value;
        correction += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    let at = |fraction: f64| values[(count as f64 * fraction).ceil() as usize - 1];
    json!({"count": count, "min": values[0], "max": values[count - 1], "mean": (sum + correction) / count as f64,
        "p50": at(0.5), "p95": at(0.95), "p99": at(0.99)})
}

fn compact_readback(path: &Path, cases: &Path) -> io::Result<Value> {
    let bytes = bytes(path)?.ok_or_else(|| invalid("Missing readback"))?;
    let mut report: Map<String, Value> = parse(path, &bytes)?;
    if let Some(signals) = report.get_mut("signals") {
        let signals = signals
            .as_object_mut()
            .ok_or_else(|| invalid("Expected readback signals object"))?;
        for signal in signals.values_mut() {
            let signal = signal
                .as_object_mut()
                .ok_or_else(|| invalid("Expected readback signal object"))?;
            let Some(counts) = signal.get_mut("counts") else {
                continue;
            };
            let counts = counts
                .as_object_mut()
                .ok_or_else(|| invalid("Expected readback counts object"))?;
            let lists: Vec<_> = counts
                .iter()
                .filter(|(_, value)| value.is_array())
                .map(|(name, _)| name.clone())
                .collect();
            for key in lists {
                let Some(Value::Array(items)) = counts.remove(&key) else {
                    unreachable!("collected list keys")
                };
                counts.insert(format!("{key}_count"), json!(items.len()));
                if !items.is_empty() {
                    counts.insert(
                        format!("{key}_sample"),
                        json!(&items[..items.len().min(20)]),
                    );
                }
            }
        }
    }
    let relative = path
        .strip_prefix(cases)
        .map_err(io::Error::other)?
        .to_str()
        .ok_or_else(|| invalid("Readback path is not UTF-8"))?;
    report.insert(
        "raw_report_sha256".into(),
        json!(format!("{:x}", Sha256::digest(bytes))),
    );
    report.insert("raw_report_path".into(), json!(relative));
    Ok(Value::Object(report))
}

fn readbacks(case: &Path, cases: &Path) -> io::Result<Vec<Value>> {
    let root = case.join("readbacks");
    let mut paths = Vec::new();
    if optional_directory(&root)? {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(invalid(format!(
                    "Linked readback directory: {}",
                    entry.path().display()
                )));
            }
            if !kind.is_dir() {
                continue;
            }
            let path = entry.path().join("readback.json");
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => paths.push((metadata.modified()?, path)),
                Ok(_) => return Err(invalid(format!("Invalid readback: {}", path.display()))),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    // Keep the original stable order for files with the same modification timestamp.
    paths.sort_by_key(|(timestamp, _)| *timestamp);
    paths
        .into_iter()
        .map(|(_, path)| compact_readback(&path, cases))
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Request {
    Response {
        raw_bytes: u64,
        wire_bytes: u64,
        http_ms: Option<f64>,
    },
    #[serde(other)]
    Other,
}

fn signal_summary(path: &Path) -> io::Result<Value> {
    let rows = rows(path)?
        .ok_or_else(|| invalid(format!("Missing request history: {}", path.display())))?;
    let mut timings = Vec::new();
    let (mut count, mut raw, mut wire) = (0, 0_u64, 0_u64);
    for row in rows {
        if let Request::Response {
            raw_bytes,
            wire_bytes,
            http_ms,
        } = row
        {
            count += 1;
            raw = raw
                .checked_add(raw_bytes)
                .ok_or_else(|| invalid("Raw byte total overflow"))?;
            wire = wire
                .checked_add(wire_bytes)
                .ok_or_else(|| invalid("Wire byte total overflow"))?;
            timings.extend(http_ms);
        }
    }
    Ok(
        json!({"requests":count, "raw_bytes":raw, "gzip_wire_bytes":wire,
        "raw_to_gzip_ratio":(wire != 0).then(|| raw as f64 / wire as f64), "request_latency_ms":quantiles(&mut timings),
        "latency_scope":"HTTP admission per batch: 1000 metrics/logs or 30 spans, not per record or durable visibility",
        "compression_scope":"OTLP request payload; not native on-disk codec ratio"}),
    )
}

#[derive(Deserialize)]
struct ReadEvent {
    signal: String,
    kind: String,
    result: String,
    query_ms: Option<Value>,
}

fn live_reads(path: &Path) -> io::Result<Option<Value>> {
    let Some(rows) = rows::<ReadEvent>(path)? else {
        return Ok(None);
    };
    let mut signals = Map::new();
    for signal in SIGNALS {
        let mut kinds = Map::new();
        for kind in ["recent", "old"] {
            let mut outcomes = BTreeMap::new();
            let mut times = Vec::new();
            for row in rows
                .iter()
                .filter(|row| row.signal == signal && row.kind == kind)
            {
                let time = row
                    .query_ms
                    .as_ref()
                    .and_then(Value::as_f64)
                    .ok_or_else(|| {
                        invalid(format!("Missing or invalid {signal} {kind} query latency"))
                    })?;
                *outcomes.entry(&row.result).or_insert(0) += 1;
                times.push(time);
            }
            kinds.insert(
                kind.to_owned(),
                json!({"outcomes":outcomes, "query_latency_ms":quantiles(&mut times)}),
            );
        }
        signals.insert(signal.to_owned(), Value::Object(kinds));
    }
    Ok(Some(Value::Object(signals)))
}

fn compare(root: &Path, name: &str) -> io::Result<Value> {
    if name.len() != 32
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(
            "Expected a 32-character lowercase hexadecimal case ID",
        ));
    }
    let results = root.join("results");
    let cases = results.join("cases");
    let case = cases.join(name);
    let data = case.join("data");
    for path in [&results, &cases, &case, &data] {
        if !optional_directory(path)? {
            return Err(invalid(format!(
                "Missing evidence directory: {}",
                path.display()
            )));
        }
    }
    let mut readbacks = readbacks(&case, &cases)?.into_iter();
    let header = required(&case.join("case.json"))?;
    let status = required(&case.join("status.json"))?;
    let fixture = required(&case.join("fixture.json"))?;
    let mut signals = Map::new();
    for name in SIGNALS {
        let directory = data.join(name);
        optional_directory(&directory)?;
        signals.insert(
            name.to_owned(),
            signal_summary(&directory.join("requests.jsonl"))?,
        );
    }
    let mut report = json!({"run":name, "case":header,"status":status,"fixture":fixture,
        "readback":readbacks.next(), "later_readbacks":readbacks.collect::<Vec<_>>(),
        "resources":resources::summarize(&case.join("resources.jsonl"))?, "signals":signals,
        "performance_scope":"Level-3 correctness/recovery diagnostics; not a repeated capacity benchmark"});
    let reader = data.join("reader");
    if optional_directory(&reader)?
        && let Some(reads) = live_reads(&reader.join("reads.jsonl"))?
    {
        report["live_reads"] = reads;
    }
    for phase in ["before", "after"] {
        let folder = case.join(format!("storage-{phase}"));
        if optional_directory(&folder)?
            && let Some(value) = optional(&folder.join("storage.json"))?
        {
            report[format!("storage_{phase}")] = value;
        }
    }
    for key in ["recovery", "status-first-attempt"] {
        if let Some(value) = optional(&case.join(format!("{key}.json")))? {
            report[key] = value;
        }
    }
    let mut metadata_limitations = Vec::new();
    for key in ["environment", "kubernetes-version", "contract"] {
        let file = format!("{key}.json");
        if let Some(value) = optional(&case.join(&file))? {
            report[key] = value;
        } else if let Some(value) = optional(&results.join(&file))? {
            metadata_limitations.push(format!("{file}: legacy case has no frozen per-case snapshot; lab-level capture may postdate it"));
            report[key] = value;
        }
    }
    if !metadata_limitations.is_empty() {
        report["metadata_limitations"] = json!(metadata_limitations);
    }
    Ok(report)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.as_slice() == ["--source-sha256"] {
        println!("{}", env!("REPORT_SOURCE_SHA256"));
        return io::stdout().flush();
    }
    if args.as_slice() == ["--evidence"]
        || args.as_slice() == ["--clickstack-bootstrap"]
        || args.as_slice() == ["--clickstack-bootstrap-replay"]
        || args.as_slice() == ["--signoz-bootstrap"]
        || args.as_slice() == ["--signoz-bootstrap-replay"]
    {
        let mut raw = Vec::new();
        io::stdin().take(LIMIT + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > LIMIT {
            return Err(invalid("Oversized evidence request"));
        }
        let value = if args[0] == "--clickstack-bootstrap" {
            bootstrap::run(
                &env::current_dir()?,
                &serde_json::from_slice(&raw).map_err(io::Error::other)?,
            )?
        } else if args[0] == "--clickstack-bootstrap-replay" {
            bootstrap::replay(&serde_json::from_slice(&raw).map_err(io::Error::other)?)?
        } else if args[0] == "--signoz-bootstrap" {
            signoz_bootstrap::run(
                &env::current_dir()?,
                &serde_json::from_slice(&raw).map_err(io::Error::other)?,
            )?
        } else if args[0] == "--signoz-bootstrap-replay" {
            signoz_bootstrap::replay(&serde_json::from_slice(&raw).map_err(io::Error::other)?)?
        } else {
            evidence::evaluate(
                &env::current_dir()?,
                serde_json::from_slice(&raw).map_err(io::Error::other)?,
            )?
        };
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &value).map_err(io::Error::other)?;
        writeln!(stdout)?;
        return stdout.flush();
    }
    let [case] = args.as_slice() else {
        return Err(invalid("Usage: incident-kubernetes-case-report CASE"));
    };
    let case = case
        .to_str()
        .ok_or_else(|| invalid("Expected UTF-8 case ID"))?;
    let report = compare(&env::current_dir()?, case)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report).map_err(io::Error::other)?;
    writeln!(stdout)?;
    stdout.flush()
}

#[cfg(test)]
mod tests;
