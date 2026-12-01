//! Reduce append-only fault traffic without querying the storage cluster.
use crate::resources::capture;
use crate::{Result, invalid};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_RECORD: u64 = 1024 * 1024;
const REPORT_STAGES: [&str; 4] = ["ack", "ambiguous", "get", "get_error"];

fn decode<T: DeserializeOwned>(row: &[u8]) -> Result<T> {
    serde_json::from_slice(row).map_err(io::Error::other)
}

fn read_rows(
    path: &Path,
    live: bool,
    optional: bool,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    capture::unlinked(
        path.parent()
            .ok_or_else(|| invalid("Missing journal parent"))?,
    )?;
    let initial = match fs::symlink_metadata(path) {
        Ok(value) if value.is_file() => value,
        Ok(_) => return Err(invalid("Expected regular traffic journal")),
        Err(error) if optional && error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let compatible = |value: &fs::Metadata| {
        value.is_file()
            && initial.dev() == value.dev()
            && initial.ino() == value.ino()
            && if live {
                initial.len() <= value.len()
            } else {
                capture::stamp(&initial) == capture::stamp(value)
            }
    };
    if !compatible(&file.metadata()?) {
        return Err(invalid("Traffic journal changed while opening"));
    }
    let mut source = BufReader::new((&file).take(initial.len()));
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut source)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() as u64 > MAX_RECORD {
            return Err(invalid("Oversized traffic record"));
        }
        if line.last() != Some(&b'\n') {
            if live {
                break;
            }
            return Err(invalid(format!(
                "Incomplete durable journal: {}",
                path.display()
            )));
        }
        visit(&line)?;
    }
    capture::unlinked(path)?;
    if source.into_inner().limit() != 0
        || !compatible(&file.metadata()?)
        || !compatible(&fs::symlink_metadata(path)?)
    {
        return Err(invalid("Traffic journal changed while reading"));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Object {
    key: String,
    #[serde(flatten)]
    fields: Map<String, Value>,
}
#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum WriterRow {
    Attempt {
        object: Object,
    },
    Ack {
        key: String,
        #[serde(default)]
        time: Option<f64>,
    },
    Ambiguous {
        key: String,
    },
}
#[derive(Serialize)]
struct Attempt {
    object: Object,
    acked: bool,
}
#[derive(Default, Deserialize, PartialEq)]
struct Totals {
    ack: usize,
    ambiguous: usize,
}

fn fold_writer(
    path: &Path,
    live: bool,
    optional: bool,
    mut observe_ack: impl FnMut(Option<f64>) -> Result<()>,
) -> Result<(Vec<Attempt>, Totals)> {
    let mut values = Vec::<Attempt>::new();
    let mut positions = BTreeMap::new();
    let mut totals = Totals::default();
    read_rows(path, live, optional, |row| {
        let (key, acked) = match decode::<WriterRow>(row)? {
            WriterRow::Attempt { object } => {
                let key = &object.key;
                if key.is_empty() || positions.insert(key.clone(), Some(values.len())).is_some() {
                    return Err(invalid(
                        "Invalid or duplicate traffic attempt: ".to_owned() + key,
                    ));
                }
                values.push(Attempt {
                    object,
                    acked: false,
                });
                return Ok(());
            }
            WriterRow::Ack { key, time } => {
                observe_ack(time)?;
                (key, true)
            }
            WriterRow::Ambiguous { key } => (key, false),
        };
        let index = positions
            .get_mut(&key)
            .and_then(Option::take)
            .ok_or_else(|| {
                invalid("Outcome without unique preceding attempt: ".to_owned() + &key)
            })?;
        values[index].acked = acked;
        totals.ack += usize::from(acked);
        totals.ambiguous += usize::from(!acked);
        Ok(())
    })?;
    Ok((values, totals))
}

fn attempts(path: &Path, optional: bool) -> Result<Vec<Attempt>> {
    Ok(fold_writer(path, false, optional, |_| Ok(()))?.0)
}

fn capture_prefix(source: &Path, output: &Path, recorded_time: Option<f64>) -> Result<Value> {
    for path in [source, output] {
        if !path.is_absolute() || fs::canonicalize(path)?.as_os_str() != path.as_os_str() {
            return Err(invalid("Prefix paths must be canonical absolute paths"));
        }
        capture::unlinked(path)?;
    }
    if !fs::symlink_metadata(output)?.is_dir() {
        return Err(invalid("Expected real prefix output directory"));
    }
    if recorded_time.is_some_and(|value| !value.is_finite() || value <= 0.0) {
        return Err(invalid("Invalid historical prefix timestamp"));
    }
    for name in ["churn.jsonl", "prefix.json", "prefix.tmp"] {
        match fs::symlink_metadata(output.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("Prefix evidence already exists; preserve it")),
        }
    }
    // Keep the original ordering: publish exact complete raw rows before parsing.
    // read_rows fixes the initial byte frame while allowing a live append-only tail.
    let journal = output.join("churn.jsonl");
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&journal)?;
    read_rows(source, true, false, |row| stream.write_all(row))?;
    stream.sync_all()?;
    drop(stream);
    let acknowledgements = attempts(&journal, false)?
        .iter()
        .filter(|row| row.acked)
        .count();
    if acknowledgements < 5 {
        return Err(invalid("No live ACK prefix to repair"));
    }
    let captured_at = match recorded_time {
        Some(value) => value,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs_f64(),
    };
    let receipt = json!({"ack_objects": acknowledgements, "captured_at": captured_at});
    let temporary = output.join("prefix.tmp");
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    serde_json::to_writer_pretty(&mut stream, &receipt)?;
    stream.write_all(b"\n")?;
    stream.sync_all()?;
    drop(stream);
    fs::hard_link(&temporary, output.join("prefix.json"))?;
    fs::remove_file(&temporary)?;
    File::open(output)?.sync_all()?;
    File::open(
        output
            .parent()
            .ok_or_else(|| invalid("Missing prefix parent"))?,
    )?
    .sync_all()?;
    Ok(receipt)
}

fn optional_capture(path: PathBuf) -> Result<Option<capture::Capture>> {
    match capture::Capture::read(path) {
        Ok(capture) => Ok(Some(capture)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn check_completed(
    result: Option<&capture::Capture>,
    status: Option<&capture::Capture>,
    regular: &Totals,
    multipart: &[Attempt],
) -> Result<()> {
    let passed = status
        .map(|row| {
            row.value["passed"]
                .as_bool()
                .ok_or_else(|| invalid("Invalid fault status"))
        })
        .transpose()?
        .unwrap_or(false);
    if result.is_none() && passed {
        return Err(invalid("Completed fault case lacks its original result"));
    }
    if let Some(result) = result {
        let reported: Totals =
            serde_json::from_value(result.value["writer"].clone()).map_err(io::Error::other)?;
        if &reported != regular {
            return Err(invalid(
                "Retained writer history differs from completed fault counts",
            ));
        }
        if let Some(row) = result.value.get("multipart")
            && row["completed_objects"].as_u64() != Some(multipart.len() as u64)
        {
            return Err(invalid(
                "Completed multipart case lacks its retained history",
            ));
        }
        result.unchanged()?;
    }
    if let Some(status) = status {
        status.unchanged()?;
    }
    Ok(())
}

fn history(root: &Path) -> Result<(Vec<Attempt>, usize)> {
    capture::unlinked(root)?;
    let mut folders = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"fault-") {
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(invalid("Linked fault history directory"));
            }
            if kind.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    folders.sort_unstable();
    let mut values = Vec::new();
    let mut seen = BTreeSet::new();
    for folder in &folders {
        let status = optional_capture(folder.join("status.json"))?;
        let result = optional_capture(folder.join("result.json"))?;
        let (regular, totals) = fold_writer(&folder.join("churn.jsonl"), false, true, |_| Ok(()))?;
        let multipart = attempts(&folder.join("multipart.jsonl"), true)?;
        check_completed(result.as_ref(), status.as_ref(), &totals, &multipart)?;
        for attempt in regular.into_iter().chain(multipart) {
            if !seen.insert(attempt.object.key.clone()) {
                return Err(invalid(
                    "Repeated object across histories: ".to_owned() + &attempt.object.key,
                ));
            }
            values.push(attempt);
        }
    }
    Ok((values, folders.len()))
}

#[derive(Deserialize)]
struct Sample {
    stage: String,
    #[serde(default)]
    time: Option<f64>,
    #[serde(default)]
    seconds: Option<f64>,
}
impl Sample {
    fn time(&self) -> Result<f64> {
        self.time
            .filter(|&time| time >= 0.0)
            .ok_or_else(|| invalid("Missing or invalid completion time"))
    }
    fn millis(&self) -> Result<f64> {
        let time = self
            .seconds
            .ok_or_else(|| invalid("Missing completion duration"))?
            * 1000.0;
        if time.is_finite() && time >= 0.0 {
            return Ok(time);
        }
        Err(invalid("Invalid completion duration"))
    }
}

fn progress(case: &Path, since: f64) -> Result<[usize; 2]> {
    let mut counts = [0; 2];
    fold_writer(&case.join("churn.jsonl"), true, true, |time| {
        let time = time
            .filter(|&time| time >= 0.0)
            .ok_or_else(|| invalid("Missing or invalid completion time"))?;
        counts[0] += usize::from(time >= since);
        Ok(())
    })?;
    read_rows(&case.join("reader.jsonl"), true, true, |row| {
        let event: Sample = decode(row)?;
        if event.stage == "get" && event.time()? >= since {
            counts[1] += 1;
        }
        Ok(())
    })?;
    Ok(counts)
}

#[derive(Deserialize)]
struct Mark {
    phase: String,
    time: f64,
}

fn samples(case: &Path, name: &str, stages: &[&str]) -> Result<Vec<Sample>> {
    let mut out = Vec::new();
    read_rows(&case.join(name), false, true, |row| {
        let sample: Sample = decode(row)?;
        if !stages.contains(&sample.stage.as_str()) {
            return Err(invalid(
                "Unknown traffic event: ".to_owned() + &sample.stage,
            ));
        }
        if sample.stage != "attempt" {
            sample.time()?;
            if sample.stage != "wrong" {
                sample.millis()?;
            }
            out.push(sample);
        }
        Ok(())
    })?;
    Ok(out)
}

fn distribution(mut milliseconds: Vec<f64>, duration: f64) -> Value {
    let count = milliseconds.len();
    let mut result = json!({
        "count": count,
        "ops_per_second": count as f64 / duration,
    });
    if count != 0 {
        milliseconds.sort_unstable_by(f64::total_cmp);
        result["p50_ms"] = json!(milliseconds[count.div_ceil(2) - 1]);
        result["p99_ms"] = json!(milliseconds[count - count / 100 - 1]);
        result["max_ms"] = json!(milliseconds[count - 1]);
    }
    result
}

fn tally(samples: &[Sample], stages: &[&str]) -> BTreeMap<String, usize> {
    stages
        .iter()
        .map(|stage| {
            (
                stage.to_string(),
                samples.iter().filter(|row| row.stage == *stage).count(),
            )
        })
        .collect()
}

fn report(case: &Path) -> Result<Value> {
    let mut marks = Vec::<Mark>::new();
    let mut names = BTreeSet::new();
    read_rows(&case.join("phases.jsonl"), false, false, |row| {
        let mark: Mark = decode(row)?;
        if mark.phase.is_empty()
            || mark.time < 1.0
            || !names.insert(mark.phase.clone())
            || marks.last().is_some_and(|prior| mark.time <= prior.time)
        {
            return Err(invalid("Duplicate or nonadvancing traffic phase mark"));
        }
        marks.push(mark);
        Ok(())
    })?;
    let first = marks
        .first()
        .ok_or_else(|| invalid("Missing traffic phase marks"))?;
    let writes = samples(case, "churn.jsonl", &["attempt", "ack", "ambiguous"])?;
    let reads = samples(case, "reader.jsonl", &["get", "get_error", "wrong"])?;
    let mut previous = first.time;
    let mut longest = None::<f64>;
    for row in reads.iter().filter(|row| row.stage == "get") {
        let time = row.time()?;
        let gap = time - previous;
        longest = Some(longest.map_or(gap, |value| value.max(gap)));
        previous = time;
    }
    let longest = longest.ok_or_else(|| invalid("No successful GET to measure completion gaps"))?;
    let mut sections = Map::new();
    for pair in marks.windows(2) {
        let [begin, end] = pair else { unreachable!() };
        let duration = end.time - begin.time;
        let mut section = json!({"seconds": duration});
        for stage in REPORT_STAGES {
            let mut values = Vec::new();
            let source = if matches!(stage, "ack" | "ambiguous") {
                &writes
            } else {
                &reads
            };
            for row in source.iter().filter(|row| row.stage == stage) {
                if row.time()? >= begin.time && row.time()? < end.time {
                    values.push(row.millis()?);
                }
            }
            section[stage] = distribution(values, duration);
        }
        sections.insert(begin.phase.clone(), section);
    }
    let (history, cases) = history(
        case.parent()
            .ok_or_else(|| invalid("Missing case parent"))?,
    )?;
    Ok(json!({
        "report": {
            "phases": sections,
            "writer": tally(&writes, &["ack", "ambiguous"]),
            "reader": tally(&reads, &["get", "get_error", "wrong"]),
            "longest_read_completion_gap_seconds": longest,
            "cumulative_ack_objects": history.iter().filter(|attempt| attempt.acked).count(),
            "histories": cases,
        },
        "history": history,
    }))
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
enum Request {
    History {
        root: PathBuf,
    },
    Attempts {
        path: PathBuf,
    },
    Prefix {
        path: PathBuf,
    },
    CapturePrefix {
        source: PathBuf,
        output: PathBuf,
        captured_at: Option<f64>,
    },
    Progress {
        case: PathBuf,
        since: f64,
    },
    Report {
        case: PathBuf,
    },
}

pub fn request(raw: &[u8]) -> Result<Value> {
    match decode(raw)? {
        Request::History { root } => Ok(json!(history(&root)?.0)),
        Request::Attempts { path } => Ok(json!(attempts(&path, false)?)),
        Request::Prefix { path } => {
            let acknowledgements = attempts(&path, false)?
                .iter()
                .filter(|row| row.acked)
                .count();
            if acknowledgements < 5 {
                return Err(invalid("No live ACK prefix to repair"));
            }
            Ok(json!(acknowledgements))
        }
        Request::CapturePrefix {
            source,
            output,
            captured_at,
        } => capture_prefix(&source, &output, captured_at),
        Request::Progress { case, since } => Ok(json!(progress(&case, since)?)),
        Request::Report { case } => report(&case),
    }
}

#[cfg(test)]
mod tests;
