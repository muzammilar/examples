use crate::{Result, count, directories, field, invalid, journal, read, seconds, text};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::Path};

const OUTCOMES: [&str; 3] = ["ack", "ambiguous", "rejected"];
const READ_METRICS: [&str; 5] = ["search", "search_error", "get", "get_error", "stale"];

struct Write {
    time: f64,
    rows: usize,
    stage: String,
}

struct Read {
    time: f64,
    elapsed: f64,
    ack_age: f64,
    stage: String,
    extra_attempts: u64,
    recovered_attempt: bool,
}

struct Request {
    time: f64,
    elapsed: f64,
    all_acked: bool,
}

#[derive(Ord, PartialOrd, Eq, PartialEq)]
enum RequestKey {
    Explicit(String),
    Legacy(u64, String),
}

fn distribution(values: impl Iterator<Item = f64>) -> Value {
    let mut samples: Vec<_> = values.map(|value| value * 1000.0).collect();
    samples.sort_unstable_by(f64::total_cmp);
    let count = samples.len();
    if count == 0 {
        return json!({"count": 0});
    }
    json!({
        "count": count,
        "p50_ms": samples[(count * 50).div_ceil(100) - 1],
        "p99_ms": samples[(count * 99).div_ceil(100) - 1],
        "max_ms": samples[count - 1],
    })
}

fn optional_count(event: &Value, key: &str, default: u64) -> Result<u64> {
    if event.get(key).is_some() {
        count(event, key)
    } else {
        Ok(default)
    }
}

fn completion_gap(times: impl Iterator<Item = f64>, start: Option<f64>, end: f64) -> f64 {
    let timestamps = start.into_iter().chain(times).chain(start.map(|_| end));
    timestamps
        .collect::<Vec<_>>()
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .reduce(f64::max)
        .unwrap_or(0.0)
}

pub fn summarize(case: &Path) -> Result<Value> {
    directories(case)?;
    let metadata = case.join("case.json");
    let sharded = metadata.try_exists()? && text(&read(&metadata)?, "mode")? == "sharded";
    let mut writes = Vec::new();
    let mut requests = BTreeMap::<RequestKey, Request>::new();
    journal(&case.join("writer.jsonl"), |event| {
        let stage = text(&event, "stage")?;
        let rows = field(&event, "rows")?
            .as_array()
            .filter(|rows| !rows.is_empty())
            .ok_or_else(|| invalid("empty or invalid writer batch"))?;
        let time = seconds(&event, "time")?;
        if OUTCOMES.contains(&stage) {
            let key = if let Some(Value::String(id)) =
                event.get("request_id").filter(|id| id.as_str() != Some(""))
            {
                RequestKey::Explicit(id.clone())
            } else {
                RequestKey::Legacy(
                    count(&rows[0], "version")?,
                    text(&event, "server")?.to_owned(),
                )
            };
            let request = requests.entry(key).or_insert(Request {
                time,
                elapsed: seconds(&event, "seconds")?,
                all_acked: true,
            });
            request.all_acked &= stage == "ack";
        } else if stage != "attempt" {
            return Err(invalid("unknown writer event").into());
        }
        writes.push(Write {
            time,
            rows: rows.len(),
            stage: stage.to_owned(),
        });
        Ok(())
    })?;

    let mut reads = Vec::new();
    journal(&case.join("reader.jsonl"), |event| {
        let stage = text(&event, "stage")?;
        if stage != "wrong" && !READ_METRICS.contains(&stage) {
            return Err(invalid("unknown reader event").into());
        }
        let allowance = if sharded
            && matches!(stage, "search" | "search_error")
            && optional_count(&event, "tenant", 0)? == 0
        {
            3
        } else {
            1
        };
        let recovered_attempt = matches!(stage, "search" | "get" | "stale")
            && event
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| !error.is_empty());
        reads.push(Read {
            time: seconds(&event, "time")?,
            elapsed: if stage == "wrong" {
                0.0
            } else {
                seconds(&event, "seconds")?
            },
            ack_age: if stage == "stale" {
                seconds(&event, "ack_age_seconds")?
            } else {
                0.0
            },
            stage: stage.to_owned(),
            extra_attempts: optional_count(&event, "attempts", 1)?.saturating_sub(allowance),
            recovered_attempt,
        });
        Ok(())
    })?;

    let mut marks = Vec::new();
    journal(&case.join("phases.jsonl"), |event| {
        marks.push((text(&event, "phase")?.to_owned(), seconds(&event, "time")?));
        Ok(())
    })?;
    let last_write = writes.iter().map(|event| event.time).reduce(f64::max);
    let last_read = reads.iter().map(|event| event.time).reduce(f64::max);
    let last_observation = last_write.into_iter().chain(last_read).reduce(f64::max);
    if let Some((last_phase, last_time)) = marks.last()
        && !matches!(last_phase.as_str(), "verified" | "aborted")
        && let Some(last) = last_observation.filter(|last| *last > *last_time)
    {
        marks.push(("last_durable_observation".into(), last.next_up()));
    }

    let mut phases = Map::new();
    for pair in marks.windows(2) {
        let (phase, start) = &pair[0];
        let end = pair[1].1;
        let duration = end - start;
        if !duration.is_finite() || duration <= 0.0 || phases.contains_key(phase) {
            return Err(invalid("expected strictly ordered, distinct workload phases").into());
        }
        let within = |time| *start <= time && time < end;
        let mut output = json!({"seconds": duration});
        for stage in OUTCOMES {
            let rows: usize = writes
                .iter()
                .filter(|event| event.stage == stage && within(event.time))
                .map(|event| event.rows)
                .sum();
            output[stage] = json!({"rows": rows, "rows_per_second": rows as f64 / duration});
        }
        let selected = requests.values().filter(|request| within(request.time));
        output["write_requests"] = distribution(selected.clone().map(|request| request.elapsed));
        output["successful_write_requests"] = distribution(
            selected
                .clone()
                .filter(|request| request.all_acked)
                .map(|request| request.elapsed),
        );
        output["unresolved_or_rejected_write_requests"] = distribution(
            selected
                .filter(|request| !request.all_acked)
                .map(|request| request.elapsed),
        );
        let observed = reads.iter().filter(|event| within(event.time));
        for stage in READ_METRICS {
            let events = observed.clone().filter(|event| event.stage == stage);
            let mut value = distribution(events.clone().map(|event| event.elapsed));
            value["operations_per_second"] = json!(events.count() as f64 / duration);
            output[stage] = value;
        }
        output["additional_read_attempts"] = json!(
            observed
                .clone()
                .map(|event| event.extra_attempts)
                .sum::<u64>()
        );
        output["successful_operations_with_failed_attempts"] = json!(
            observed
                .clone()
                .filter(|event| event.recovered_attempt)
                .count()
        );
        output["stale_ack_age"] = distribution(
            observed
                .filter(|event| event.stage == "stale")
                .map(|event| event.ack_age),
        );
        phases.insert(phase.clone(), output);
    }
    let start = marks.first().map(|(_, time)| *time);
    let read_end = last_read.or(start).unwrap_or(0.0);
    let writer_end = marks
        .iter()
        .find(|(phase, _)| phase == "reconcile")
        .map(|(_, time)| *time)
        .or(last_write)
        .or(start)
        .unwrap_or(0.0);
    let mut totals = BTreeMap::new();
    for stage in ["attempt", "ack", "ambiguous", "rejected"] {
        totals.insert(
            stage,
            writes
                .iter()
                .filter(|event| event.stage == stage)
                .map(|event| event.rows)
                .sum::<usize>(),
        );
    }
    let read_counts: BTreeMap<_, _> = READ_METRICS
        .into_iter()
        .chain(["wrong"])
        .map(|stage| {
            (
                stage,
                reads.iter().filter(|event| event.stage == stage).count(),
            )
        })
        .collect();
    Ok(json!({
        "phases": phases,
        "writer_rows": totals,
        "pending_outcome_rows": totals["attempt"] as i64 - totals["ack"] as i64 - totals["ambiguous"] as i64 - totals["rejected"] as i64,
        "completion_gap_scope": "from baseline to writer-stop reconciliation marker (ACK) or last durable role observation; intentional post-writer-stop reconciliation excluded",
        "read_operations": read_counts,
        "longest_successful_completion_gap_seconds": {
            "search": completion_gap(reads.iter().filter(|event| event.stage == "search").map(|event| event.time),start,read_end),
            "get": completion_gap(reads.iter().filter(|event| event.stage == "get").map(|event| event.time),start,read_end),
            "ack": completion_gap(writes.iter().filter(|event| event.stage == "ack").map(|event| event.time),start,writer_end),
        },
        "write_request_latency_samples": requests.len(),
        "scope": "rate-limited fault observations; API latency excludes local journal fsync; not a capacity benchmark",
    }))
}
