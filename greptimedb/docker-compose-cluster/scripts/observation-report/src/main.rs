use chrono::{DateTime, Datelike};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Number, Value, json};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

mod acknowledgements;
mod disruption;
mod operator;
mod region;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize, Serialize)]
struct Marker {
    phase: String,
    at: String,
}

#[derive(Deserialize)]
struct Bounds {
    markers: Vec<Marker>,
    finished_at: String,
}

fn iso_time(value: &str) -> Result<i64> {
    // Greptime emits nanosecond timestamps. Match the controller's microsecond
    // resolution before deciding on which side of a phase boundary they fall.
    let date = DateTime::parse_from_rfc3339(value)?;
    if !(1..=9999).contains(&date.year()) {
        return Err("observation clock outside supported range".into());
    }
    Ok(date.timestamp_micros())
}

fn time(value: &Value) -> Result<i64> {
    if let Some(value) = value.as_str() {
        return iso_time(value);
    }
    let epoch = value.as_f64().ok_or("invalid observation clock")?;
    let seconds = epoch.floor();
    let micros = ((epoch - seconds) * 1e6).round_ties_even();
    if !(-62_135_596_800.0..253_402_300_800.0).contains(&seconds) {
        return Err("observation clock outside supported range".into());
    }
    Ok(seconds as i64 * 1_000_000 + micros as i64)
}

struct Timeline<'a> {
    marks: &'a [Marker],
    micros: Vec<i64>,
    finished: i64,
}

impl<'a> Timeline<'a> {
    fn new(config: &'a Bounds) -> Result<Self> {
        let mut names = HashSet::new();
        let micros = config
            .markers
            .iter()
            .map(|marker| {
                if marker.phase.is_empty() || !names.insert(&marker.phase) {
                    return Err("phase names must be unique and nonempty".into());
                }
                iso_time(&marker.at)
            })
            .collect::<Result<Vec<_>>>()?;
        let finished = iso_time(&config.finished_at)?;
        if micros.is_empty()
            || !micros.is_sorted()
            || micros.last().is_some_and(|at| *at > finished)
        {
            return Err("phase markers and finish must be ordered".into());
        }
        Ok(Self {
            marks: &config.markers,
            micros,
            finished,
        })
    }

    fn phase(&self, at: &Value) -> Result<usize> {
        let at = time(at)?;
        if at > self.finished {
            return Err("operation completed after the experiment ended".into());
        }
        self.micros
            .partition_point(|mark| *mark <= at)
            .checked_sub(1)
            .ok_or_else(|| "operation completed before the experiment started".into())
    }

    fn seconds(&self, phase: usize) -> f64 {
        let end = self.micros.get(phase + 1).copied().unwrap_or(self.finished);
        (end - self.micros[phase]) as f64 / 1e6
    }
}

#[derive(Deserialize)]
struct WriteEvent {
    stage: String,
    #[serde(default)]
    at: Value,
    count: Option<u64>,
    #[serde(default)]
    first: u64,
    #[serde(default)]
    last: u64,
    #[serde(default, deserialize_with = "reported_latency")]
    latency_ms: Option<Number>,
}

fn reported_latency<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<Number>, D::Error> {
    Number::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReadOutcome {
    Ok,
    Error,
    Missing,
    Stale,
    Wrong,
}

#[derive(Deserialize)]
struct ReadEvent {
    at: Value,
    outcome: ReadOutcome,
    latency_ms: Number,
}

#[derive(Default)]
struct Phase {
    reads: [u64; 5],
    writes: [u64; 2],
    acked_rows: u64,
    latencies: [Vec<Number>; 4],
}

fn latency(samples: &mut Vec<Number>, value: Number) -> Result<()> {
    if value
        .as_f64()
        .is_none_or(|sample| sample < 0.0 || !sample.is_finite())
    {
        return Err("invalid latency".into());
    }
    samples.push(value);
    Ok(())
}

impl Phase {
    fn write(&mut self, event: WriteEvent) -> Result<()> {
        let ack = event.stage == "ack";
        self.writes[usize::from(!ack)] += 1;
        if ack {
            let rows = match event.count {
                Some(rows) => rows,
                None => event
                    .last
                    .checked_sub(event.first)
                    .ok_or("reversed ACK range")?,
            };
            self.acked_rows = self
                .acked_rows
                .checked_add(rows)
                .ok_or("ACK row count overflow")?;
        }
        if let Some(value) = event.latency_ms {
            latency(&mut self.latencies[if ack { 2 } else { 3 }], value)?;
        }
        Ok(())
    }

    fn read(&mut self, event: ReadEvent) -> Result<()> {
        let index = event.outcome as usize;
        self.reads[index] += 1;
        latency(
            &mut self.latencies[usize::from(index != 0)],
            event.latency_ms,
        )
    }

    fn report(mut self, seconds: f64) -> Value {
        let [ok, error, missing, stale, wrong] = self.reads;
        let [acked, ambiguous] = self.writes;
        let attempts = acked + ambiguous;
        let mut metrics = json!({
            "seconds": seconds,
            "read_ok": ok, "read_error": error, "read_missing": missing, "read_stale": stale, "read_wrong": wrong,
            "write_acked_requests": acked, "write_ambiguous_requests": ambiguous, "write_acked_rows": self.acked_rows,
            "write_completed_requests": attempts,
            "write_ack_fraction": (attempts != 0).then(|| acked as f64 / attempts as f64),
            "write_acked_rows_per_second": (seconds != 0.0).then(|| self.acked_rows as f64 / seconds),
            "read_ok_per_second": (seconds != 0.0).then(|| ok as f64 / seconds),
        });
        for (kind, samples) in [
            "read_ok",
            "read_unsuccessful",
            "write_ack",
            "write_ambiguous",
        ]
        .into_iter()
        .zip(&mut self.latencies)
        {
            samples.sort_by(|a, b| a.as_f64().unwrap().total_cmp(&b.as_f64().unwrap()));
            metrics[format!("{kind}_samples")] = samples.len().into();
            for q in [50, 99] {
                let rank = (samples.len() as u128 * q).div_ceil(100);
                metrics[format!("{kind}_p{q}_ms")] = if rank > 0 {
                    Value::Number(samples[rank as usize - 1].clone())
                } else {
                    Value::Null
                };
            }
        }
        metrics
    }

    fn failures(&self, name: &str, failures: &mut Vec<String>) {
        let [ok, _, missing, stale, wrong] = self.reads;
        if wrong != 0 {
            failures.push(format!("{name}: incorrect baseline values"));
        }
        if (name == "before" || name == "after") && ok == 0 {
            failures.push(format!("{name}: no successful live reads"));
        }
        if name == "after" && (missing != 0 || stale != 0) {
            failures.push("after: baseline missing/stale after native recovery".into());
        }
    }
}

enum JournalTail {
    Parse,
    Ignore,
    RequireNewline,
}

fn replay<T: DeserializeOwned>(
    path: &Path,
    tail: JournalTail,
    mut observe: impl FnMut(T) -> Result<()>,
) -> Result<usize> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(format!("expected a regular journal: {}", path.display()).into());
    }
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = String::new();
    let mut count = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if !line.ends_with('\n') {
            match tail {
                JournalTail::Ignore => break,
                JournalTail::RequireNewline => {
                    return Err(format!(
                        "{}:{}: incomplete journal record",
                        path.display(),
                        count + 1
                    )
                    .into());
                }
                JournalTail::Parse => {}
            }
        }
        count += 1;
        let parsed = (|| observe(serde_json::from_str(&line)?))();
        parsed.map_err(|error| format!("{}:{count}: {error}", path.display()))?;
    }
    Ok(count)
}

fn summarize(writer: &Path, reader: &Path, bounds: Bounds) -> Result<Value> {
    let timeline = Timeline::new(&bounds)?;
    let mut metrics: Vec<_> = timeline.marks.iter().map(|_| Phase::default()).collect();
    replay(writer, JournalTail::Parse, |event: WriteEvent| {
        if event.stage == "ack" || event.stage == "ambiguous" {
            let phase = timeline.phase(&event.at)?;
            metrics[phase].write(event)?;
        }
        Ok(())
    })?;
    let count = replay(reader, JournalTail::Parse, |event: ReadEvent| {
        let phase = timeline.phase(&event.at)?;
        metrics[phase].read(event)
    })?;
    if count == 0 {
        return Err("reader produced no observations".into());
    }
    let mut failures = Vec::new();
    let phases: serde_json::Map<_, _> = metrics
        .into_iter()
        .enumerate()
        .map(|(i, phase)| {
            let name = &timeline.marks[i].phase;
            phase.failures(name, &mut failures);
            (name.clone(), phase.report(timeline.seconds(i)))
        })
        .collect();
    Ok(json!({
        "phase_assignment": "request completion timestamp; raw reads retain start times",
        "reader_scope": "preloaded immutable baseline, not read-after-write freshness",
        "markers": bounds.markers, "phases": phases, "contract_failures": failures,
    }))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [flag] = args.as_slice()
        && flag == "--source-sha256"
    {
        writeln!(io::stdout().lock(), "{}", env!("PHASE_SOURCE_SHA256"))?;
        io::stdout().flush()?;
        return Ok(());
    }
    if let [flag] = args.as_slice()
        && flag == "--phase-protocol"
    {
        writeln!(io::stdout().lock(), "writer-reader-phase-report/1")?;
        return Ok(());
    }
    if let [flag, mode] = args.as_slice()
        && (flag == "--operator-state"
            || flag == "--region-state"
            || flag == "--disruption-state"
            || flag == "--acknowledgements")
    {
        use std::io::Read;
        let mut body = Vec::new();
        io::stdin()
            .lock()
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut body)?;
        if body.len() > 4 * 1024 * 1024 {
            return Err("operator snapshot exceeds 4 MiB".into());
        }
        let mode = mode.to_str().ok_or("invalid guard mode")?;
        let request = serde_json::from_slice(&body)?;
        let result = if flag == "--operator-state" {
            json!(operator::evaluate(mode, request)?)
        } else if flag == "--region-state" {
            region::evaluate(mode, request)?
        } else if flag == "--disruption-state" {
            disruption::evaluate(mode, request)?
        } else {
            acknowledgements::evaluate(mode, request)?
        };
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
        stdout.flush()?;
        return Ok(());
    }
    let [writer, reader] = args.as_slice() else {
        return Err("usage: greptime-observation-report WRITER READER < bounds.json".into());
    };
    let bounds = serde_json::from_reader(io::stdin().lock())?;
    let result = summarize(Path::new(writer), Path::new(reader), bounds)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &result)?;
    writeln!(stdout)?;
    Ok(())
}

#[cfg(test)]
mod tests;
