//! Completion-time phase accounting for the sharding workloads' journals.

use chrono::DateTime;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Number, Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

type Result<T> = io::Result<T>;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn epoch(at: &str) -> Result<f64> {
    let at = DateTime::parse_from_rfc3339(at).map_err(io::Error::other)?;
    // The original observers compared epoch floats after truncating ISO
    // fractions to datetime's microsecond precision.
    Ok(at.timestamp_micros() as f64 / 1_000_000.0)
}

fn journal<T: DeserializeOwned>(
    path: &Path,
    mut consume: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    let initial = fs::symlink_metadata(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let compatible = |value: &fs::Metadata| {
        value.is_file()
            && initial.is_file()
            && initial.dev() == value.dev()
            && initial.ino() == value.ino()
            && value.len() >= initial.len()
    };
    if !compatible(&file.metadata()?) {
        return Err(invalid("operation journal changed while opening"));
    }
    let mut input = BufReader::new((&file).take(initial.len()));
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut input)
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() > 1024 * 1024 {
            return Err(invalid("oversized operation journal record"));
        }
        if !line.ends_with(b"\n") {
            break;
        }
        consume(serde_json::from_slice(&line).map_err(io::Error::other)?)?;
    }
    if input.into_inner().limit() != 0
        || !compatible(&file.metadata()?)
        || !compatible(&fs::symlink_metadata(path)?)
    {
        return Err(invalid("operation journal changed while reading"));
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    One,
    Three,
    Observed,
}

impl Scope {
    fn admit(self, shard: u64) -> Result<()> {
        if (matches!(self, Self::One) && shard != 0) || (matches!(self, Self::Three) && shard >= 3)
        {
            return Err(invalid(format!("undeclared workload shard: {shard}")));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Marker {
    phase: String,
    at: String,
}

#[derive(Deserialize)]
struct Request {
    scope: Scope,
    markers: Vec<Marker>,
    ended: String,
}

#[derive(Deserialize)]
struct Writer {
    shard: u64,
    at: String,
    #[serde(flatten)]
    stage: WriteStage,
}

#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "lowercase")]
enum WriteStage {
    Attempt,
    Ack {
        count: u64,
        latency_ms: Number,
        batch_latency_ms: Option<Number>,
    },
    Error {
        latency_ms: Number,
        #[serde(default)]
        ambiguous: bool,
    },
}

#[derive(Deserialize)]
struct Reader {
    shard: u64,
    at: String,
    outcome: ReadOutcome,
    latency_ms: Number,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReadOutcome {
    Ok,
    Error,
    Wrong,
    Missing,
}

impl ReadOutcome {
    fn success(self) -> bool {
        matches!(self, Self::Ok)
    }

    fn mismatch(self) -> bool {
        matches!(self, Self::Wrong | Self::Missing)
    }
}

fn compare_latency(left: &Number, right: &Number) -> Ordering {
    fn compare_integer_float(integer: u64, floating: f64) -> Ordering {
        // 2^64 is the first float above the unsigned counter range.
        if floating >= (u64::MAX as f64) {
            return Ordering::Less;
        }
        integer.cmp(&(floating as u64)).then_with(|| {
            if floating.fract() == 0.0 {
                Ordering::Equal
            } else {
                Ordering::Less
            }
        })
    }
    match (left.as_u64(), right.as_u64()) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(a), None) => compare_integer_float(a, right.as_f64().unwrap()),
        (None, Some(b)) => compare_integer_float(b, left.as_f64().unwrap()).reverse(),
        (None, None) => left
            .as_f64()
            .unwrap()
            .partial_cmp(&right.as_f64().unwrap())
            .unwrap(),
    }
}

#[derive(Default)]
struct Latency(Vec<Number>);

impl Latency {
    fn add(&mut self, value: Number) -> Result<()> {
        if !value.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0) {
            return Err(invalid("invalid operation latency"));
        }
        self.0.push(value);
        Ok(())
    }

    fn summary(mut self) -> Value {
        self.0.sort_by(compare_latency);
        let count = self.0.len();
        let rank = |quantile: f64| {
            self.0
                .get(((count as f64 * quantile).ceil() as usize).saturating_sub(1))
        };
        let max = self.0.last().and_then(|highest| {
            self.0
                .iter()
                .find(|value| compare_latency(value, highest).is_eq())
        });
        json!({
            "count": count, "p50_ms": rank(0.50), "p99_ms": rank(0.99),
            "max_ms": max,
        })
    }
}

#[derive(Default)]
struct Operations {
    attempted: u64,
    acked_rows: u64,
    ambiguous: u64,
    wrong_or_missing: u64,
    write_ok: Latency,
    write_errors: Latency,
    batch_completion: Latency,
    read_ok: Latency,
    read_errors: Latency,
}

impl Operations {
    fn writer(&mut self, event: WriteStage) -> Result<()> {
        match event {
            WriteStage::Attempt => self.attempted += 1,
            WriteStage::Ack {
                count,
                latency_ms,
                batch_latency_ms,
            } => {
                self.acked_rows = self
                    .acked_rows
                    .checked_add(count)
                    .ok_or_else(|| invalid("acknowledged row count overflow"))?;
                self.batch_completion
                    .add(batch_latency_ms.unwrap_or_else(|| latency_ms.clone()))?;
                self.write_ok.add(latency_ms)?;
            }
            WriteStage::Error {
                latency_ms,
                ambiguous,
            } => {
                self.ambiguous += u64::from(ambiguous);
                self.write_errors.add(latency_ms)?;
            }
        }
        Ok(())
    }

    fn reader(&mut self, event: Reader) -> Result<()> {
        if event.outcome.success() {
            self.read_ok.add(event.latency_ms)
        } else {
            self.wrong_or_missing += u64::from(event.outcome.mismatch());
            self.read_errors.add(event.latency_ms)
        }
    }

    fn summary(self, duration: f64) -> Value {
        json!({
            "attempted_requests": self.attempted,
            "acknowledged_rows": self.acked_rows,
            "ambiguous_commit_responses": self.ambiguous,
            "wrong_or_missing_reads": self.wrong_or_missing,
            "acked_rows_per_second": (duration > 0.0).then(|| self.acked_rows as f64 / duration),
            "batch_completion_with_retries": self.batch_completion.summary(),
            "write_ok": self.write_ok.summary(),
            "write_errors": self.write_errors.summary(),
            "read_ok": self.read_ok.summary(),
            "read_errors": self.read_errors.summary(),
        })
    }
}

#[derive(Default)]
struct ReadWindow {
    ok: u64,
    errors: u64,
    last: Option<f64>,
    gap: Option<f64>,
}

impl ReadWindow {
    fn observe(&mut self, at: f64, status: ReadOutcome) {
        if !status.success() {
            self.errors += 1;
            return;
        }
        self.ok += 1;
        if let Some(previous) = self.last.replace(at) {
            let span = at - previous;
            self.gap = Some(self.gap.map_or(span, |other| other.max(span)));
        }
    }

    fn summary(self) -> Value {
        json!({
            "read_ok": self.ok, "read_errors": self.errors,
            "longest_gap_between_successful_read_completions_seconds": self.gap,
        })
    }
}

fn observations(case: &Path, request: Request) -> Result<Value> {
    if !case.is_absolute() || !case.is_dir() || case.canonicalize()?.as_os_str() != case.as_os_str()
    {
        return Err(invalid("expected the real operation case directory"));
    }
    let ended = epoch(&request.ended)?;
    let mut bounds = request
        .markers
        .iter()
        .map(|marker| epoch(&marker.at))
        .collect::<Result<Vec<_>>>()?;
    bounds.push(ended);
    if bounds.windows(2).any(|window| window[1] < window[0]) {
        return Err(invalid("operation phases are out of order"));
    }
    let phase_at = |at| {
        let boundary = bounds.partition_point(|start| *start <= at);
        (boundary > 0 && boundary < bounds.len()).then(|| boundary - 1)
    };
    let count = request.markers.len();
    let mut phases: Vec<BTreeMap<u64, Operations>> = (0..count).map(|_| BTreeMap::new()).collect();
    let mut windows = BTreeMap::<u64, ReadWindow>::new();
    let mut shards: BTreeSet<_> = match request.scope {
        Scope::One => BTreeSet::from([0]),
        Scope::Three => BTreeSet::from([0, 1, 2]),
        Scope::Observed => BTreeSet::new(),
    };
    journal(&case.join("writes.jsonl"), |event: Writer| {
        request.scope.admit(event.shard)?;
        shards.insert(event.shard);
        if let Some(index) = phase_at(epoch(&event.at)?) {
            phases[index]
                .entry(event.shard)
                .or_default()
                .writer(event.stage)?;
        }
        Ok(())
    })?;
    let mut violations = 0_u64;
    journal(&case.join("reads.jsonl"), |event: Reader| {
        let at = epoch(&event.at)?;
        request.scope.admit(event.shard)?;
        shards.insert(event.shard);
        violations += u64::from(event.outcome.mismatch());
        windows
            .entry(event.shard)
            .or_default()
            .observe(at, event.outcome);
        if let Some(index) = phase_at(at) {
            phases[index]
                .entry(event.shard)
                .or_default()
                .reader(event)?;
        }
        Ok(())
    })?;
    let summaries: Vec<_> = request
        .markers
        .into_iter()
        .zip(phases)
        .zip(bounds.windows(2))
        .map(|((marker, mut operations), window)| {
            let duration = window[1] - window[0];
            let shard_reports: BTreeMap<_, _> = shards
                .iter()
                .map(|shard| {
                    (shard.to_string(), operations.remove(shard).unwrap_or_default().summary(duration))
                })
                .collect();
            json!({"phase": marker.phase, "start": marker.at, "seconds": duration, "shards": shard_reports})
        })
        .collect();
    let outages: BTreeMap<_, _> = shards
        .iter()
        .map(|shard| {
            (
                shard.to_string(),
                windows.remove(shard).unwrap_or_default().summary(),
            )
        })
        .collect();
    Ok(json!({
        "reader_scope": "immutable prior ACK bodies, or seeded customers when no earlier orders exist; not fresh-write visibility lag",
        "reader_interval_ms": 100,
        "reader_timeout_seconds": 3,
        "phase_assignment": "completion timestamp; raw events also retain start time",
        "phases": summaries,
        "shard_reads": outages,
        "contract_failures": violations,
    }))
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [argument] = args.as_slice() else {
        return Err(invalid(
            "usage: shard-observation-report CASE < request.json",
        ));
    };
    let mut output = io::stdout().lock();
    if argument == "--source-sha256" {
        writeln!(output, "{}", env!("OBSERVATION_SOURCE_SHA256"))?;
    } else {
        const LIMIT: usize = 1024 * 1024;
        let mut raw = Vec::new();
        io::stdin()
            .lock()
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > LIMIT {
            return Err(invalid("operation report request exceeds 1 MiB"));
        }
        let request = serde_json::from_slice(&raw).map_err(io::Error::other)?;
        let value = observations(Path::new(argument), request)?;
        serde_json::to_writer(&mut output, &value).map_err(io::Error::other)?;
        writeln!(output)?;
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_matches_the_legacy_microsecond_boundary() -> Result<()> {
        assert_eq!(
            epoch("2026-11-16T00:00:00.123456999Z")?,
            epoch("2026-11-16T00:00:00.123456+00:00")?
        );
        assert!(epoch("2026-11-16T00:00:00.123457Z")? > epoch("2026-11-16T00:00:00.123456Z")?);
        Ok(())
    }

    #[test]
    fn nearest_rank_retains_exact_numeric_types_and_stable_max() -> Result<()> {
        let mut latency = Latency::default();
        latency.add(Number::from(1))?;
        latency.add(Number::from(2))?;
        latency.add(Number::from_f64(2.0).unwrap())?;
        let result = latency.summary();
        assert!(result["p50_ms"].is_u64());
        assert!(result["p99_ms"].is_f64());
        assert!(result["max_ms"].is_u64());
        assert_eq!(result["max_ms"], 2);
        Ok(())
    }

    #[test]
    fn ranks_do_not_round_wide_integer_samples() -> Result<()> {
        let mut latency = Latency::default();
        latency.add(Number::from(9_007_199_254_740_993_u64))?;
        latency.add(Number::from_f64(9_007_199_254_740_992.0).unwrap())?;
        assert_eq!(latency.summary()["max_ms"], 9_007_199_254_740_993_u64);
        Ok(())
    }
}
