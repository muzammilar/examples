//! Curate the retained query and ingestion comparison without contacting either backend.
mod baseline;
mod cells;
mod recovery;
mod resources;
mod storage;
mod witness;

use chrono::{DateTime, FixedOffset, SecondsFormat, Timelike};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 32 * 1024 * 1024;
const BACKENDS: [&str; 2] = ["greptime", "victoria"];
const SIGNALS: [&str; 2] = ["metrics", "logs"];
const QUERIES: [&str; 3] = ["metric-count", "metric-sum", "log-count"];
type Timestamp = DateTime<FixedOffset>;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn optional_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Expected an owned directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    if !optional_dir(directory)? {
        return Ok(Vec::new());
    }
    let mut files = fs::read_dir(directory)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    files.sort();
    Ok(files)
}

fn directories(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for path in files(directory)? {
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Unexpected linked evidence: {}",
                path.display()
            )));
        }
        if kind.is_dir() {
            directories.push(path);
        }
    }
    Ok(directories)
}

fn open_evidence(path: &Path) -> io::Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => File::open(path).map(Some),
        Ok(_) => Err(invalid(format!(
            "Expected an owned evidence file: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let Some(file) = open_evidence(path)? else {
        return Ok(None);
    };
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(invalid(format!("Oversized evidence: {}", path.display())));
    }
    Ok(Some(data))
}

fn required_bytes(path: &Path) -> io::Result<Vec<u8>> {
    read_bytes(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))
}

fn parse(path: &Path, data: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(data).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn optional(path: &Path) -> io::Result<Option<Value>> {
    read_bytes(path)?.map(|data| parse(path, &data)).transpose()
}

fn required(path: &Path) -> io::Result<Value> {
    optional(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))
}

fn records(path: &Path, data: &[u8]) -> io::Result<Vec<Value>> {
    data.split(|b| *b == b'\n')
        .filter(|line| line.starts_with(b"{"))
        .map(|line| parse(path, line))
        .collect()
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| invalid(format!("Missing {name}")))
}

fn text<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn uint(value: &Value, name: &str) -> io::Result<u64> {
    field(value, name)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn float(value: &Value, name: &str) -> io::Result<f64> {
    field(value, name)?
        .as_f64()
        .filter(|number| number.is_finite() && *number >= 0.0)
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn stamp(value: &str) -> io::Result<Timestamp> {
    let time = DateTime::parse_from_rfc3339(value).map_err(io::Error::other)?;
    time.with_nanosecond(time.nanosecond() / 1_000 * 1_000)
        .ok_or_else(|| invalid("Invalid observation clock"))
}

fn iso(time: Timestamp) -> String {
    time.to_rfc3339_opts(
        if time.nanosecond() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        },
        false,
    )
}

fn relative<'a>(path: &'a Path, root: &Path) -> io::Result<&'a str> {
    path.strip_prefix(root)
        .map_err(io::Error::other)?
        .to_str()
        .ok_or_else(|| invalid("Expected UTF-8 evidence path"))
}

fn name(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Expected UTF-8 evidence name"))
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn status(path: &Path) -> io::Result<Value> {
    Ok(optional(&path.join("status.json"))?
        .unwrap_or_else(|| json!({"passed":false,"state":"unfinished"})))
}

fn fixture(case: &Path, metadata: &Value) -> io::Result<Value> {
    let fixture = required(&case.join("fixture.json"))?;
    let run = name(case)?;
    if text(metadata, "run")? != run || text(&fixture, "run")? != run {
        return Err(invalid(format!(
            "Evidence identities differ in {}",
            case.display()
        )));
    }
    Ok(fixture)
}

fn signal_directories(case: &Path) -> io::Result<Vec<(&'static str, &'static str, PathBuf)>> {
    let mut signals = Vec::new();
    for backend in BACKENDS {
        let directory = case.join(backend);
        if !optional_dir(&directory)? {
            continue;
        }
        for signal in SIGNALS {
            let path = directory.join(signal);
            if optional_dir(&path)? {
                signals.push((backend, signal, path));
            }
        }
    }
    Ok(signals)
}

fn summary(mut values: Vec<f64>) -> Value {
    if values.is_empty() {
        return json!({"samples":0});
    }
    values.sort_unstable_by(f64::total_cmp);
    let count = values.len();
    let median = if count.is_multiple_of(2) {
        (values[count / 2 - 1] + values[count / 2]) / 2.0
    } else {
        values[count / 2]
    };
    let iqr = if count == 1 {
        0.0
    } else {
        let quartile = |i: usize| {
            let position = (count - 1) * i;
            let (low, remainder) = (position / 4, position % 4);
            (values[low] * (4 - remainder) as f64 + values[low + 1] * remainder as f64) / 4.0
        };
        quartile(3) - quartile(1)
    };
    json!({"samples":count,"median":median,"min":values[0],"max":values[count-1],"iqr":iqr})
}

fn query_suite(root: &Path, directory: &Path, status: Value) -> io::Result<Value> {
    let passed = field(&status, "passed")?
        .as_bool()
        .ok_or_else(|| invalid("Invalid query suite status"))?;
    let mut inventory = std::collections::BTreeSet::new();
    if passed && (uint(&status, "trials")? != 3 || uint(&status, "first_plus_warm_queries")? != 31)
    {
        return Err(invalid(
            "Passed query suite has an unsupported trial contract",
        ));
    }
    let mut trials = Vec::new();
    for index in directories(directory)? {
        for backend in directories(&index)? {
            for query in directories(&backend)? {
                let path = query.join("queries.json");
                let Some(value) = optional(&path)? else {
                    continue;
                };
                let trial: usize = name(&index)?.parse().map_err(io::Error::other)?;
                let backend_name = name(&backend)?;
                let query_name = name(&query)?;
                let samples = field(&value, "samples")?
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("Query trial lacks samples"))?;
                let times: Vec<_> = samples[1..]
                    .iter()
                    .map(|s| float(s, "request_decode_ms"))
                    .collect::<io::Result<_>>()?;
                let all_correct = samples.iter().try_fold(true, |all, row| {
                    let correct = field(row, "correct")?
                        .as_bool()
                        .ok_or_else(|| invalid("Invalid query correctness receipt"))?;
                    Ok::<_, io::Error>(all && correct)
                })?;
                if passed
                    && (trial >= 3
                        || !BACKENDS.contains(&backend_name)
                        || !QUERIES.contains(&query_name)
                        || value["backend"] != backend_name
                        || value["query"] != query_name
                        || samples.len() != 31
                        || !all_correct
                        || !inventory.insert((
                            trial,
                            backend_name.to_owned(),
                            query_name.to_owned(),
                        )))
                {
                    return Err(invalid(
                        "Passed query suite lacks exact complete trial evidence",
                    ));
                }
                trials.push(json!({
                    "trial": trial,
                    "backend": field(&value,"backend")?,
                    "query": field(&value,"query")?,
                    "first_query_ms": float(&samples[0],"request_decode_ms")?,
                    "warm_ms": summary(times),
                    "all_answers_correct": all_correct,
                    "raw_samples": samples,
                    "source_report": relative(&path,root)?,
                }));
            }
        }
    }
    if passed && inventory.len() != 3 * BACKENDS.len() * QUERIES.len() {
        return Err(invalid(
            "Passed query suite lacks the declared trial inventory",
        ));
    }
    let mut aggregates = Map::new();
    for backend in BACKENDS {
        for query in QUERIES {
            let selected: Vec<_> = trials
                .iter()
                .filter(|trial| trial["backend"] == backend && trial["query"] == query)
                .collect();
            let first = selected
                .iter()
                .map(|trial| float(trial, "first_query_ms"))
                .collect::<io::Result<_>>()?;
            let warm = selected
                .iter()
                .filter_map(|trial| trial["warm_ms"]["median"].as_f64())
                .collect();
            aggregates.insert(
                format!("{backend}:{query}"),
                json!({"first_query_ms":summary(first),"warm_trial_median_ms":summary(warm)}),
            );
        }
    }
    Ok(json!({"status":status,"trials":trials,"summary":aggregates}))
}

fn comparison(root: &Path) -> io::Result<Value> {
    let results = root.join("results");
    if !optional_dir(&results)? {
        return Err(invalid("Missing result tree"));
    }
    let mut queries = Vec::new();
    for directory in directories(&results.join("queries"))? {
        if let Some(value) = optional(&directory.join("status.json"))? {
            queries.push(query_suite(root, &directory, value)?);
        }
    }
    let (batches, mut measured) = cells::measurements(root, &results)?;
    let windows = resources::windows(&results, &mut measured)?;
    let mut matrices = Vec::new();
    for directory in directories(&results.join("benchmarks"))? {
        if let Some(configuration) = optional(&directory.join("matrix.json"))? {
            let verdict = status(&directory)?;
            let passed = field(&verdict, "passed")?
                .as_bool()
                .ok_or_else(|| invalid("Invalid matrix status"))?;
            if passed {
                let expected = uint(&configuration, "trials")?;
                let matrix = relative(&directory, root)?;
                let mut trials = std::collections::BTreeSet::new();
                for cell in measured
                    .iter()
                    .filter(|cell| cell["case"]["matrix"] == matrix)
                {
                    let trial = uint(&cell["case"], "trial")?;
                    if cell["status"]["passed"] != true
                        || trial >= expected
                        || !trials.insert(trial)
                    {
                        return Err(invalid("Passed matrix has a failed or duplicate trial"));
                    }
                }
                if expected == 0 || trials.len() as u64 != expected {
                    return Err(invalid("Passed matrix lacks the declared trial inventory"));
                }
            }
            matrices.push(json!({"configuration":configuration,"status":verdict}));
        }
    }
    let teardowns = cells::teardowns(root, &results, &measured)?;
    Ok(json!({
        "completed_teardowns":teardowns,"matrices":matrices,"equal_acknowledgement_durability":false,"overall_winner":null,
        "scope":"Level-3 bounded screens and paced healthy ingestion; different persistence contracts, no overall capacity/durability winner",
        "queries":queries,"batch_screens":batches,"measured_cells":measured,"resource_windows":windows,
        "limits":[
            "Queries use 3 alternating fresh-role-restart trials with 30 identical warm queries after the first. Host page cache is retained; these samples do not establish sustained query capacity or a p99 tail.",
            "Batch screens use 10000 records/signal/cell, not sustained capacity; timing is per batch and includes the declared client boundary.",
            "Healthy ingestion has 60s warmup/300s measurement; two closed-loop workers each wait 200ms after a 1000-record request. Paced completed rates are not maximum capacity.",
            "Each measured trial starts with fresh volumes and an identical million-record logical seed; system order alternates. Namespace IDs differ; seed, timestamps and payloads are fixed.",
            "Full invocation resource windows include preflight, rebuild, setup, transitions and readback; do not rank per-engine resource cost from these aggregate totals.",
            "Native VictoriaLogs small/big-part codec counters are reported separately. Comparable Greptime/VictoriaMetrics codec ratios and unavailable device IOPS/latency remain gaps; wire compression is distinct.",
        ],
    }))
}

fn publish(reports: &Path, name: &str, report: &Value) -> io::Result<()> {
    let target = reports.join(name);
    // A replay that changes no measured field does not churn the published bytes.
    if optional(&target)?.is_some_and(|prior| &prior == report) {
        return Ok(());
    }
    let mut output = tempfile::NamedTempFile::new_in(reports)?;
    serde_json::to_writer_pretty(&mut output, report).map_err(io::Error::other)?;
    writeln!(output)?;
    output.as_file().sync_all()?;
    output.persist(target).map_err(io::Error::other)?;
    File::open(reports)?.sync_all()
}

fn main() -> io::Result<()> {
    let root = env::current_dir()?;
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["--source-sha256"] {
        let mut stream = io::stdout().lock();
        writeln!(stream, "{}", env!("COMPARISON_REPORT_SOURCE_SHA256"))?;
        stream.flush()?;
        return Ok(());
    }
    let admission = match args.as_slice() {
        [mode] if mode == "witness-inventory" => Some(witness::inventory(&root)?),
        [mode] if mode == "teardown-admission" => Some(witness::teardown(&root)?),
        [mode, cut, paths @ ..] if mode == "live-observations" && !paths.is_empty() => {
            Some(witness::live(&root, cut, paths)?)
        }
        [mode, directory, report] if mode == "readback-admission" => {
            Some(witness::readback(&root, directory, report)?)
        }
        [mode] if mode == "storage-admission" => {
            let mut data = Vec::new();
            io::stdin().lock().take(LIMIT + 1).read_to_end(&mut data)?;
            if data.len() as u64 > LIMIT {
                return Err(invalid("Storage evidence exceeds 32 MiB"));
            }
            Some(storage::check(&serde_json::from_slice(&data)?)?)
        }
        _ => None,
    };
    if let Some(admission) = admission {
        let mut stream = io::stdout().lock();
        serde_json::to_writer(&mut stream, &admission).map_err(io::Error::other)?;
        writeln!(stream)?;
        stream.flush()?;
        return Ok(());
    }
    if let [mode, window] = args.as_slice()
        && mode == "resources"
    {
        let summary = resources::report(Path::new(window))?;
        let mut stream = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stream, &summary).map_err(io::Error::other)?;
        writeln!(stream)?;
        return Ok(());
    }
    let [mode] = args.as_slice() else {
        return Err(invalid(
            "Supply comparison, baseline, recovery or resources WINDOW",
        ));
    };
    let results = root.join("results");
    if !optional_dir(&results)? {
        return Err(invalid("Missing result tree"));
    }
    let (name, report) = match mode.as_str() {
        "comparison" => ("COMPARISON.json", comparison(&root)?),
        "baseline" => ("BASELINE.json", baseline::report(&root, &results)?),
        "recovery" => ("RECOVERY.json", recovery::report(&results)?),
        _ => return Err(invalid("Unknown saved report mode")),
    };
    let reports = results.join("reports");
    if !optional_dir(&reports)? {
        fs::create_dir(&reports)?;
    }
    publish(&reports, name, &report)?;
    println!("{}", relative(&reports.join(name), &root)?);
    Ok(())
}

#[cfg(test)]
mod tests;
