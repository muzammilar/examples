use crate::{fault_directories, field, invalid, optional_metadata};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn cases(root: &Path) -> io::Result<Vec<PathBuf>> {
    for path in root.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(invalid("Recovery history requires real directories"));
        }
    }
    fault_directories(root)
}

fn journal(path: &Path) -> io::Result<Vec<Value>> {
    if optional_metadata(path)?.is_none() {
        return Ok(Vec::new());
    }
    let mut stream = BufReader::new(File::open(path)?);
    let mut row = Vec::new();
    let mut events = Vec::new();
    while stream.read_until(b'\n', &mut row)? != 0 {
        if !row.ends_with(b"\n") {
            return Err(invalid(format!(
                "Incomplete durable journal: {}",
                path.display()
            )));
        }
        let value = serde_json::from_slice(&row).map_err(|error| {
            invalid(format!("{}:{}: {error}", path.display(), events.len() + 1))
        })?;
        events.push(value);
        row.clear();
    }
    Ok(events)
}

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    field(value, key)?
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| invalid(format!("Expected a nonempty string for {key}")))
}

fn number(value: &Value, key: &str) -> io::Result<f64> {
    field(value, key)?
        .as_f64()
        .filter(|number| number.is_finite() && *number >= 0.0)
        .ok_or_else(|| invalid(format!("Expected a finite nonnegative number for {key}")))
}

fn intents(events: &[Value]) -> io::Result<Vec<Value>> {
    let mut attempts = HashMap::new();
    let mut history = Vec::new();
    for event in events {
        let stage = text(event, "stage")?;
        match stage {
            "attempt" => {
                let object = field(event, "object")?;
                let key = text(object, "key")?;
                if attempts.insert(key, (history.len(), false)).is_some() {
                    return Err(invalid(format!("Duplicate attempt: {key}")));
                }
                history.push(json!({"object": object, "acked": false}));
            }
            "ack" | "ambiguous" => {
                let key = text(event, "key")?;
                let (position, terminal) = attempts
                    .get_mut(key)
                    .filter(|(_, terminal)| !*terminal)
                    .ok_or_else(|| {
                        invalid(format!("Outcome without unique preceding attempt: {key}"))
                    })?;
                *terminal = true;
                history[*position]["acked"] = json!(stage == "ack");
            }
            _ => return Err(invalid("Unexpected writer event")),
        }
    }
    Ok(history)
}

fn collect_history(
    cases: &[PathBuf],
    current: Option<(&Path, &[Value])>,
) -> io::Result<Vec<Value>> {
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    for case in cases {
        let archived;
        let records = if let Some((_, saved)) = current.filter(|(path, _)| path == case) {
            saved
        } else {
            archived = journal(&case.join("churn.jsonl"))?;
            &archived
        };
        for entry in intents(records)? {
            let key = text(field(&entry, "object")?, "key")?;
            if !seen.insert(key.to_owned()) {
                return Err(invalid(format!("Repeated object across histories: {key}")));
            }
            all.push(entry);
        }
    }
    Ok(all)
}

// Capture one byte snapshot of the live journal. Only complete durable lines
// become the fixed repair prefix; an incomplete final record remains ambiguous.
pub fn prefix(source: &Path, output: &Path, request: &Value) -> io::Result<Value> {
    const MAX_CAPTURE: u64 = 64 * 1024 * 1024;
    if !request
        .as_object()
        .is_some_and(|fields| fields.keys().all(|name| name == "captured_at"))
    {
        return Err(invalid("Invalid live prefix request fields"));
    }
    for path in [source, output] {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(invalid(
                "Prefix paths require absolute paths without parent traversal",
            ));
        }
        if fs::canonicalize(path)?.as_os_str() != path.as_os_str() {
            return Err(invalid(
                "Prefix paths must already be canonical and unlinked",
            ));
        }
        for parent in path.parent().into_iter().flat_map(Path::ancestors) {
            if !fs::symlink_metadata(parent)?.is_dir() {
                return Err(invalid("Prefix evidence requires real directories"));
            }
        }
    }
    if !fs::symlink_metadata(output)?.is_dir() {
        return Err(invalid("Prefix output must be a real directory"));
    }
    super::regular(source)?;
    for name in ["churn.jsonl", "prefix.json", "prefix.tmp"] {
        match fs::symlink_metadata(output.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("Prefix evidence already exists; preserve it")),
        }
    }
    // Optional historical time is only for deterministic offline receipt replay.
    // The live controller sends {}, and the clock is sampled after journal sync.
    let recorded_time = request.get("captured_at");
    if recorded_time.is_some_and(|value| {
        !value
            .as_f64()
            .is_some_and(|time| time.is_finite() && time > 0.0)
    }) {
        return Err(invalid("Invalid captured prefix timestamp"));
    }
    let mut data = Vec::new();
    File::open(source)?
        .take(MAX_CAPTURE + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_CAPTURE {
        return Err(invalid("Live prefix capture exceeds 64 MiB"));
    }
    let complete = data
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end + 1);
    data.truncate(complete);
    let records: Vec<Value> = data
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| serde_json::from_slice(line).map_err(io::Error::other))
        .collect::<io::Result<_>>()?;
    let ack_objects = intents(&records)?
        .iter()
        .filter(|entry| entry["acked"] == true)
        .count();
    if ack_objects < 5 {
        return Err(invalid("No complete live ACK prefix to repair"));
    }
    let mut journal = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join("churn.jsonl"))?;
    journal.write_all(&data)?;
    journal.sync_all()?;
    drop(journal);
    let captured_at = if let Some(value) = recorded_time {
        value.clone()
    } else {
        json!(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs_f64()
        )
    };
    let receipt = json!({"ack_objects": ack_objects, "captured_at": captured_at});
    let temporary = output.join("prefix.tmp");
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    serde_json::to_writer_pretty(&mut stream, &receipt).map_err(io::Error::other)?;
    stream.write_all(b"\n")?;
    stream.sync_all()?;
    drop(stream);
    // Atomic no-overwrite publication; an earlier failed receipt is never replaced.
    fs::hard_link(&temporary, output.join("prefix.json"))?;
    fs::remove_file(&temporary)?;
    File::open(output)?.sync_all()?;
    // The controller just created this directory; persist its parent entry too.
    File::open(
        output
            .parent()
            .ok_or_else(|| invalid("Missing prefix parent"))?,
    )?
    .sync_all()?;
    Ok(receipt)
}

pub fn history(root: &Path) -> io::Result<Value> {
    Ok(Value::Array(collect_history(&cases(root)?, None)?))
}

struct Observation<'a> {
    stage: &'a str,
    time: f64,
    milliseconds: f64,
}

fn observations<'a>(records: &'a [Value], stages: &[&str]) -> io::Result<Vec<Observation<'a>>> {
    let mut values = Vec::new();
    for record in records {
        let stage = text(record, "stage")?;
        if stage == "attempt" && stages.contains(&"ack") {
            continue;
        }
        if !stages.contains(&stage) {
            return Err(invalid(format!("Unexpected workload event: {stage}")));
        }
        let time = number(record, "time")?;
        if values
            .last()
            .is_some_and(|previous: &Observation<'_>| previous.time > time)
        {
            return Err(invalid("Workload event clock regressed"));
        }
        let milliseconds = if stage == "wrong" {
            0.0
        } else {
            number(record, "seconds")? * 1000.0
        };
        if !milliseconds.is_finite() {
            return Err(invalid("Workload latency overflow"));
        }
        values.push(Observation {
            stage,
            time,
            milliseconds,
        });
    }
    Ok(values)
}

fn distribution(
    events: &[Observation<'_>],
    stage: &str,
    start: f64,
    end: f64,
) -> io::Result<Value> {
    let mut values: Vec<_> = events
        .iter()
        .filter(|event| event.stage == stage && start <= event.time && event.time < end)
        .map(|event| event.milliseconds)
        .collect();
    let count = values.len();
    let rate = count as f64 / (end - start);
    if !rate.is_finite() {
        return Err(invalid("Workload rate overflow"));
    }
    if values.is_empty() {
        return Ok(json!({"count": count, "ops_per_second": rate}));
    }
    values.sort_unstable_by(f64::total_cmp);
    Ok(json!({
        "count": count,
        "ops_per_second": rate,
        "p50_ms": values[(count * 50).div_ceil(100) - 1],
        "p99_ms": values[(count * 99).div_ceil(100) - 1],
        "max_ms": values[count - 1]
    }))
}

pub fn report(root: &Path, case: &OsStr) -> io::Result<Value> {
    let cases = cases(root)?;
    let path = cases
        .iter()
        .find(|path| path.file_name() == Some(case))
        .ok_or_else(|| invalid("Select an owned fault history"))?;
    let phases = journal(&path.join("phases.jsonl"))?;
    if phases.len() < 2 {
        return Err(invalid("No complete workload phase interval"));
    }
    let reads = journal(&path.join("reader.jsonl"))?;
    let writes = journal(&path.join("churn.jsonl"))?;
    let readers = observations(&reads, &["get", "get_error", "wrong"])?;
    let writers = observations(&writes, &["ack", "ambiguous"])?;
    let mut sections = Map::new();
    let mut seen = HashSet::new();
    for phase in &phases {
        if !seen.insert(text(phase, "phase")?) {
            return Err(invalid("Repeated workload phase"));
        }
    }
    for pair in phases.windows(2) {
        let start = number(&pair[0], "time")?;
        let end = number(&pair[1], "time")?;
        if start >= end {
            return Err(invalid("Workload phases are not strictly increasing"));
        }
        let mut section = json!({"seconds": end - start});
        for (stage, events) in [
            ("ack", &writers),
            ("ambiguous", &writers),
            ("get", &readers),
            ("get_error", &readers),
        ] {
            section[stage] = distribution(events, stage, start, end)?;
        }
        sections.insert(text(&pair[0], "phase")?.to_owned(), section);
    }
    let mut last = number(&phases[0], "time")?;
    let mut gap = None::<f64>;
    for event in readers.iter().filter(|value| value.stage == "get") {
        let elapsed = event.time - last;
        gap = Some(gap.map_or(elapsed, |longest| longest.max(elapsed)));
        last = event.time;
    }
    let gap = gap.ok_or_else(|| invalid("No successful reader observation"))?;
    let count = |events: &[Observation<'_>], stage| {
        events.iter().filter(|event| event.stage == stage).count()
    };
    let history = collect_history(&cases, Some((path, &writes)))?;
    let metrics = json!({
        "phases": sections,
        "writer": {
            "ack": count(&writers, "ack"),
            "ambiguous": count(&writers, "ambiguous")
        },
        "reader": {
            "get": count(&readers, "get"),
            "get_error": count(&readers, "get_error"),
            "wrong": count(&readers, "wrong")
        },
        "longest_read_completion_gap_seconds": gap,
        "cumulative_ack_objects": history.iter().filter(|entry| entry["acked"] == true).count(),
        "histories": cases.len()
    });
    Ok(json!({"report": metrics, "history": history}))
}
