use crate::{fault_directories, field, invalid, optional_metadata};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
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
