//! Publish saved JuiceFS evidence and plan native object readback.
mod audit;
mod logical_copy;
mod readiness;
mod resources;
mod teardown;

use chrono::DateTime;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const JSON_LIMIT: usize = 16 * 1024 * 1024;
const LINE_LIMIT: usize = 1024 * 1024;
const ROLES: [&str; 3] = ["files-writer", "files-reader", "cold-reader"];
const RECEIPTS: [&str; 6] = [
    "verification",
    "recovery",
    "locks",
    "logical-copy",
    "remnants",
    "stopped-state",
];

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn regular(path: &Path) -> io::Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => File::open(path).map(Some),
        Ok(_) => Err(invalid(format!(
            "Expected a regular file: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn real_directory(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid(format!(
            "Expected a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn bounded_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let Some(file) = regular(path)? else {
        return Ok(None);
    };
    let mut data = Vec::new();
    file.take((JSON_LIMIT + 1) as u64).read_to_end(&mut data)?;
    if data.len() > JSON_LIMIT {
        return Err(invalid(format!("Oversized receipt: {}", path.display())));
    }
    Ok(Some(data))
}

fn evidence(path: &Path) -> io::Result<Option<Value>> {
    bounded_bytes(path)?
        .map(|data| parse(&data, path))
        .transpose()
}

fn parse(data: &[u8], path: &Path) -> io::Result<Value> {
    serde_json::from_slice(data).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn lines(path: &Path, visitor: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let file =
        regular(path)?.ok_or_else(|| invalid(format!("Missing journal: {}", path.display())))?;
    read_lines(file, path, visitor)
}

fn read_lines(
    file: impl Read,
    path: &Path,
    mut visitor: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take((LINE_LIMIT + 1) as u64)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.len() > LINE_LIMIT {
            return Err(invalid(format!(
                "Oversized journal record: {}",
                path.display()
            )));
        }
        visitor(&line)?;
    }
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| invalid(format!("Missing {name}")))
}

fn integer(value: &Value, name: &str) -> io::Result<u64> {
    field(value, name)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn decimal(value: &Value, name: &str) -> io::Result<f64> {
    field(value, name)?
        .as_f64()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn string<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn milliseconds(stamp: &str) -> io::Result<f64> {
    let clock = DateTime::parse_from_rfc3339(stamp).map_err(io::Error::other)?;
    // The archived Docker clock was decoded at Python datetime's microsecond precision.
    Ok(clock.timestamp_micros() as f64 / 1_000_000.0 * 1_000.0)
}

#[derive(Default)]
struct Mean {
    count: usize,
    sum: f64,
    correction: f64,
}

impl Mean {
    fn observe(&mut self, value: f64) {
        let combined = self.sum + value;
        // Neumaier summation preserves low bits even when a new sample dominates the sum.
        self.correction += if self.sum.abs() >= value.abs() {
            (self.sum - combined) + value
        } else {
            (value - combined) + self.sum
        };
        self.count += 1;
        self.sum = combined;
    }

    fn value(&self) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let count = self.count as f64;
        let initial = self.sum / count;
        let remainder = (-initial).mul_add(count, self.sum) + self.correction;
        Some(initial + remainder / count)
    }
}

fn timing(values: &mut [f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_unstable_by(f64::total_cmp);
    let n = values.len();
    let mut mean = Mean::default();
    for &value in values.iter() {
        mean.observe(value);
    }
    let nearest = |percentile: usize| values[(n * percentile).div_ceil(100) - 1];
    json!({
        "n": n, "mean_ms": mean.value(),
        "p50_ms": if n.is_multiple_of(2) {(values[n / 2 - 1] + values[n / 2]) / 2.0} else {values[n / 2]},
        "p95_ms": nearest(95), "p99_ms": nearest(99), "max_ms": values[n - 1],
        "p999_ms": null,
        "note": "Nearest-rank percentiles; small samples do not qualify tails; maximum retained",
    })
}

#[derive(Default)]
struct Workload {
    writes: Vec<f64>,
    ack_ends: Vec<i64>,
    reads: Vec<f64>,
    groups: BTreeMap<String, Vec<f64>>,
    cycles: Vec<f64>,
    ambiguous: Vec<Value>,
    failed_cycles: Vec<Value>,
    processes: Vec<Value>,
    tools: Vec<Value>,
}

impl Workload {
    fn log(&mut self, path: &Path, name: &str) -> io::Result<()> {
        let role = ROLES
            .iter()
            .find(|role| name.starts_with(&format!("{role}-")));
        let mut read_latencies = Vec::new();
        let mut historical = false;
        lines(path, |line| {
            // Worker logs may contain Compose diagnostics and an incomplete last event.
            if !line.starts_with(b"{") || !line.ends_with(b"\n") {
                return Ok(());
            }
            let Ok(event) = serde_json::from_slice::<Value>(line) else {
                return Ok(());
            };
            if let Some(counters) = event.get("tool_counters") {
                self.tools.push(counters.clone());
            }
            match event.get("event").and_then(Value::as_str) {
                Some("ack") => {
                    self.writes.push(decimal(&event, "duration_ms")?);
                    self.ack_ends.push(
                        field(&event, "utc_end_ms")?
                            .as_i64()
                            .ok_or_else(|| invalid("Invalid ACK completion clock"))?,
                    );
                }
                Some("ambiguous") => {
                    self.ambiguous.push(json!({
                        "sequence": field(&event, "sequence")?, "run": field(&event, "run")?,
                        "error": field(&event, "error")?, "duration_ms": field(&event, "duration_ms")?,
                    }));
                }
                Some("body_read") => read_latencies.push(decimal(&event, "duration_ms")?),
                Some("read_cycle") => {
                    self.cycles.push(decimal(&event, "duration_ms")?);
                    historical = true;
                }
                Some("read_cycle_fail") => {
                    self.failed_cycles.push(event);
                    historical = true;
                }
                Some("resources") => self.processes.push(event),
                _ => {}
            }
            Ok(())
        })?;
        if !read_latencies.is_empty() {
            self.reads.extend(&read_latencies);
            let mode = if historical {
                "historical-live-cycle"
            } else {
                "one-shot-readback"
            };
            self.groups
                .entry(format!("{}:{mode}", role.copied().unwrap_or("None")))
                .or_default()
                .extend(read_latencies);
        }
        Ok(())
    }

    fn insert_into(mut self, row: &mut Map<String, Value>) {
        let read_groups: Map<_, _> = self
            .groups
            .into_iter()
            .map(|(role, mut values)| (role, timing(&mut values)))
            .collect();
        let largest_gap = self
            .ack_ends
            .windows(2)
            .map(|pair| i128::from(pair[1]) - i128::from(pair[0]))
            .max();
        row.extend([
            ("write_success".into(), timing(&mut self.writes)),
            ("ambiguous_publications".into(), json!(self.ambiguous)),
            (
                "read_success_mixed_diagnostics_only".into(),
                timing(&mut self.reads),
            ),
            (
                "read_success_by_role_and_approach".into(),
                json!(read_groups),
            ),
            ("largest_ack_completion_gap_ms".into(), json!(largest_gap)),
            (
                "complete_historical_read_cycles".into(),
                timing(&mut self.cycles),
            ),
            ("failed_read_cycles".into(), json!(self.failed_cycles)),
            ("process_resources".into(), json!(self.processes)),
            ("one_shot_lifetime_counters".into(), json!(self.tools)),
        ]);
    }
}

fn fault(path: &Path, kill: &Value) -> io::Result<Value> {
    let state = field(kill, "State")?;
    let finished = string(state, "FinishedAt")?;
    let labels = field(field(kill, "Config")?, "Labels")?;
    let mut result = json!({
        "role": string(labels, "com.docker.compose.service")?,
        "finished_at": finished, "exit_code": field(state, "ExitCode")?, "oom": field(state, "OOMKilled")?,
    });
    if let Some(restored) = evidence(&path.join("fault-restored.json"))? {
        let started = string(field(&restored, "State")?, "StartedAt")?;
        result["started_at"] = json!(started);
        result["process_down_ms"] = json!(milliseconds(started)? - milliseconds(finished)?);
    }
    Ok(result)
}

fn phase(folder: &Path) -> io::Result<Option<Value>> {
    let mut row = match evidence(&folder.join("status.json"))? {
        Some(Value::Object(status)) => status,
        Some(_) => return Err(invalid("Status receipt must be an object")),
        None => return Ok(None),
    };
    if !row.get("passed").is_some_and(Value::is_boolean) {
        return Err(invalid("Status receipt is missing its verdict"));
    }
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Expected a UTF-8 phase name"))?;
    row.insert("raw_path".into(), json!(format!("results/{name}")));
    let wall = if let Some(end) = row.get("ended_ns") {
        let start = row
            .get("started_ns")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("Invalid phase start clock"))?;
        let elapsed = end
            .as_u64()
            .and_then(|end| end.checked_sub(start))
            .ok_or_else(|| invalid("Invalid phase end clock"))?;
        json!(elapsed as f64 / 1e9)
    } else {
        Value::Null
    };
    row.insert("wall_s".into(), wall);
    if let Some(fixture) = evidence(&folder.join("fixture.json"))? {
        row.insert("fixture_id".into(), field(&fixture, "id")?.clone());
    }
    if let Some(sources) = bounded_bytes(&folder.join("source-sha256.json"))? {
        row.insert(
            "source_manifest_sha256".into(),
            json!(format!("{:x}", Sha256::digest(sources))),
        );
    }
    for name in RECEIPTS {
        if let Some(receipt) = evidence(&folder.join(format!("{name}.json")))? {
            row.insert(name.into(), receipt);
        }
    }
    if let Some(observation) = evidence(&folder.join("resource-observation.json"))? {
        if observation.get("complete").and_then(Value::as_bool) != Some(false) {
            return Err(invalid("Invalid incomplete resource capture receipt"));
        }
        row.insert("resource_observation".into(), observation);
    }
    if let Some(killed) = evidence(&folder.join("fault-killed.json"))? {
        row.insert("fault".into(), fault(folder, &killed)?);
    }
    if let Some(probe) = evidence(&folder.join("cold-probe.json"))? {
        row.insert("cold_probe".into(), json!({
            "events": field(&probe, "rows")?,
            "observation_scope": "Read join/collection occurs after restore; use native event timestamps for actual completion",
        }));
    }

    let mut workloads = Workload::default();
    let mut volumes = Vec::new();
    let mut seen_resource_window = false;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".log") {
            workloads.log(&entry.path(), name)?;
        } else if name.starts_with("volumes-") && name.ends_with(".json") {
            volumes.push(entry.path());
        } else if name.starts_with("resources-") && name.ends_with(".jsonl") {
            if seen_resource_window {
                return Err(invalid("Multiple resource journals for one phase"));
            }
            row.insert("resources".into(), resources::summarize(&entry.path())?);
            seen_resource_window = true;
        }
    }
    if !volumes.is_empty() {
        volumes.sort();
        let volumes = volumes
            .iter()
            .map(|path| {
                let Some(Value::Object(mut value)) = evidence(path)? else {
                    return Err(invalid("Expected a volume receipt object"));
                };
                value.retain(|key, _| !key.starts_with('_'));
                Ok(Value::Object(value))
            })
            .collect::<io::Result<Vec<_>>>()?;
        row.insert("volume_samples".into(), json!(volumes));
    }
    workloads.insert_into(&mut row);
    Ok(Some(Value::Object(row)))
}

fn summarize(root: &Path) -> io::Result<Value> {
    let results = root.join("results");
    real_directory(&results)?;
    let mut phase_paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(results)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Linked results entry: {}",
                entry.path().display()
            )));
        }
        if kind.is_dir() {
            phase_paths.push(entry.path());
        }
    }
    phase_paths.sort();
    let mut phases = Vec::new();
    for folder in phase_paths {
        if let Some(report) =
            phase(&folder).map_err(|error| invalid(format!("{}: {error}", folder.display())))?
        {
            phases.push(report);
        }
    }
    if phases.is_empty() {
        return Err(invalid("No saved qualification phases found"));
    }
    Ok(json!({
        "performance_depth": 3, "phases": phases,
        "limitations": [
            "One Docker VM; configured zones are not independent physical hosts/disks.",
            "Single PostgreSQL and single S3 gateway are declared dependency SPOFs; no automatic metadata HA qualification.",
            "Paced live workloads and single diagnostic baselines are not sustained or competitive capacity benchmarks.",
            "Warm mount reads do not prove object-store availability; no physical cold-disk benchmark.",
            "CPU/memory/network/I/O are owned-container observations; build workers, host controller and sampling tails are incomplete.",
            "Process rusage and one-shot counters overlap Docker samples; do not add them blindly.",
            "Compression disabled; exact ACK native bytes equal logical body bytes. Replicas, indexes, WAL and temporary files are separate.",
            "Stalled-request cancellation bounds, native restore, physical disk loss, CSI and compaction/retention expiry remain unrun.",
        ],
    }))
}

fn publish(root: &Path) -> io::Result<PathBuf> {
    let results = root.join("results");
    real_directory(&results)?;
    let path = results.join("current-report.json");
    let existing = regular(&path)?.map(|file| file.metadata()).transpose()?;
    let value = summarize(root)?;
    let mut output = tempfile::NamedTempFile::new_in(&results)?;
    serde_json::to_writer_pretty(&mut output, &value).map_err(io::Error::other)?;
    writeln!(output)?;
    if let Some(info) = existing {
        output.as_file().set_permissions(info.permissions())?;
    }
    output.as_file().sync_all()?;
    output.persist(&path).map_err(io::Error::other)?;
    File::open(&results)?.sync_all()?;
    Ok(path)
}

fn read_evidence_request() -> io::Result<Value> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut input = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input)?;
    if input.len() as u64 > LIMIT {
        return Err(invalid("Oversized recovery evidence request"));
    }
    serde_json::from_slice(&input).map_err(io::Error::other)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {
            let path = publish(&env::current_dir()?)?;
            println!("{}", path.display());
            Ok(())
        }
        [mode] if mode == "--source-sha256" => {
            println!("{}", env!("JUICEFS_REPORT_SOURCE_SHA256"));
            Ok(())
        }
        [mode, root, fixture, dump] if mode == "--audit-plan" => {
            let plan = audit::plan(Path::new(root), Path::new(fixture), Path::new(dump))?;
            serde_json::to_writer(io::stdout().lock(), &plan)?;
            Ok(())
        }
        [mode] if mode == "--readiness" || mode == "--teardown" => {
            let request = read_evidence_request()?;
            let report = if mode == "--teardown" {
                teardown::check(&request)?
            } else {
                readiness::check(&request)?
            };
            serde_json::to_writer(io::stdout().lock(), &report)?;
            Ok(())
        }
        [mode, root, metadata] if mode == "--logical-copy-plan" => {
            let request = read_evidence_request()?;
            let result = logical_copy::plan(Path::new(root), Path::new(metadata), &request)?;
            serde_json::to_writer(io::stdout().lock(), &result)?;
            Ok(())
        }
        [mode, root, archive, metadata] if mode == "--logical-copy-verify" => {
            let request = read_evidence_request()?;
            let result = logical_copy::verify(
                Path::new(root),
                Path::new(archive),
                Path::new(metadata),
                &request,
            )?;
            serde_json::to_writer(io::stdout().lock(), &result)?;
            Ok(())
        }
        _ => Err(invalid(
            "Usage: juicefs-qualification-report [--audit-plan ROOT FIXTURE DUMP | --readiness | --teardown | --logical-copy-plan ROOT DUMP | --logical-copy-verify ROOT ARCHIVE DUMP]",
        )),
    }
}

#[cfg(test)]
mod tests;
