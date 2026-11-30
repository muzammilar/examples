use super::{
    Result, Stamp, bytes, field, invalid, name, parse, relative, required_bytes, sha256, text, uint,
};
use serde_json::{Map, Number, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const TAILS: [(&str, f64); 4] = [("p50", 50.0), ("p95", 95.0), ("p99", 99.0), ("p99.9", 99.9)];
pub(super) type Window = Option<(Stamp, Stamp)>;

fn visit(path: &Path, raw: &[u8], mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
    if raw.is_empty() {
        return Ok(());
    }
    for line in raw.split(|b| *b == b'\n') {
        visit(parse(path, line)?)?;
    }
    Ok(())
}

fn stamp(row: &Value, key: &str) -> Result<Stamp> {
    Stamp::parse_from_rfc3339(text(row, key)?).map_err(std::io::Error::other)
}

fn ms(row: &Value, key: &str) -> Result<Number> {
    field(row, key)?
        .as_number()
        .filter(|ms| ms.as_f64().is_some_and(|value| value >= 0.0))
        .cloned()
        .ok_or_else(|| invalid(format!("Invalid {key}")))
}

fn sort(values: &mut [Number]) {
    values.sort_by(|a, b| a.as_f64().unwrap().total_cmp(&b.as_f64().unwrap()));
}

fn percentiles(values: &[Number]) -> Map<String, Value> {
    TAILS
        .into_iter()
        .map(|(key, q)| {
            let index = ((values.len() as f64 * q / 100.0).ceil() as usize).saturating_sub(1);
            (key.into(), Value::Number(values[index].clone()))
        })
        .collect()
}

fn mean(sorted: &[Number]) -> f64 {
    // Python's reference report sums sorted durations with compensated floating-point addition.
    let (mut hi, mut lo) = (0.0_f64, 0.0_f64);
    for value in sorted.iter().map(|point| point.as_f64().unwrap()) {
        let next = hi + value;
        lo += if hi.abs() >= value.abs() {
            (hi - next) + value
        } else {
            (value - next) + hi
        };
        hi = next;
    }
    (hi + lo) / sorted.len() as f64
}

fn summarize_timings(groups: BTreeMap<String, Vec<Number>>) -> Map<String, Value> {
    groups
        .into_iter()
        .map(|(key, mut values)| {
            sort(&mut values);
            (key, percentiles(&values).into())
        })
        .collect()
}

pub(super) fn reader(path: &Path, raw: &[u8]) -> Result<Value> {
    let (mut timings, mut ages) = (
        BTreeMap::<String, Vec<_>>::new(),
        BTreeMap::<String, Vec<_>>::new(),
    );
    visit(path, raw, |row| {
        let key = format!(
            "{}:{}:{}",
            text(&row, "signal")?,
            text(&row, "kind")?,
            text(&row, "result")?
        );
        timings
            .entry(key.clone())
            .or_default()
            .push(ms(&row, "query_ms")?);
        if row.get("sampled_ack_age_ms").is_some() {
            ages.entry(key)
                .or_default()
                .push(ms(&row, "sampled_ack_age_ms")?);
        }
        Ok(())
    })?;
    let counts: Map<_, _> = timings
        .iter()
        .map(|(key, rows)| (key.clone(), rows.len().into()))
        .collect();
    Ok(json!({
        "history_sha256": sha256(raw), "counts": counts, "native_query_ms": summarize_timings(timings),
        "sampled_ack_age_ms": summarize_timings(ages),
        "scope": "Polled old/hot and selected recent ACK point queries; observed ACK age is not exact visibility latency or physical cold-read timing",
    }))
}

fn compact(counts: &mut Map<String, Value>, key: &str) -> Result<()> {
    let Some(ids) = counts.get(key).filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let ids = ids
        .as_array()
        .ok_or_else(|| invalid("Invalid reconciled ID list"))?;
    let count = ids.len();
    let mut ranges: Vec<[u64; 2]> = Vec::new();
    for id in ids {
        let id = id
            .as_u64()
            .ok_or_else(|| invalid("Invalid reconciled ID"))?;
        if count <= 100 {
            continue;
        }
        let end = id
            .checked_add(1)
            .ok_or_else(|| invalid("Reconciled ID overflow"))?;
        if ranges.len() > 100 {
            continue;
        }
        if let Some(range) = ranges.last_mut()
            && range[1] == id
        {
            range[1] = end;
        } else {
            ranges.push([id, end]);
        }
    }
    if count > 100 {
        let truncated = ranges.len() > 100;
        ranges.truncate(100);
        counts.remove(key);
        counts.insert(format!("{key}_count"), count.into());
        counts.insert(
            format!("{key}_ranges_start_inclusive_end_exclusive"),
            json!(ranges),
        );
        counts.insert(format!("{key}_ranges_truncated"), truncated.into());
    }
    Ok(())
}

pub(super) fn compact_ids(report: &mut Value) -> Result<()> {
    let Some(signals) = report.get_mut("signals") else {
        return Ok(());
    };
    let signals = signals
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid readback signals"))?;
    for signal in signals.values_mut() {
        let signal = signal
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid readback signal"))?;
        let Some(counts) = signal.get_mut("counts") else {
            continue;
        };
        let counts = counts
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid readback counts"))?;
        compact(counts, "missing_acknowledged_ids")?;
        compact(counts, "unexpected_ids")?;
    }
    Ok(())
}

#[derive(Default)]
struct Group {
    times: Vec<Number>,
    raw: u64,
    wire: u64,
}

fn source_batches(path: &Path, raw: &[u8], window: &mut Window) -> Result<Value> {
    let mut groups = BTreeMap::<String, Group>::new();
    let add = |total: u64, n| {
        total
            .checked_add(n)
            .ok_or_else(|| invalid("Batch byte count overflow"))
    };
    visit(path, raw, |row| {
        if text(&row, "event")? != "response" {
            return Ok(());
        }
        let group = groups.entry(text(&row, "outcome")?.into()).or_default();
        let duration = if row.get("http_ms").is_some() {
            ms(&row, "http_ms")?
        } else {
            0_u64.into()
        };
        group.times.push(duration);
        group.raw = add(group.raw, uint(&row, "raw_bytes")?)?;
        group.wire = add(group.wire, uint(&row, "wire_bytes")?)?;
        let start = stamp(&row, "started_at")?;
        let end = stamp(&row, "ended_at")?;
        if end < start {
            return Err(invalid("Batch completes before it starts"));
        }
        *window = Some(window.map_or((start, end), |(low, high)| (low.min(start), high.max(end))));
        Ok(())
    })?;
    let mut summary = json!({
        "timing_scope": "HTTP batch admission, not durable commit, visibility or per-record latency",
        "timer": "Go monotonic duration, reported ms; nanosecond representation does not establish nanosecond accuracy",
    });
    for (outcome, mut group) in groups {
        if group.wire == 0 {
            return Err(invalid("Batch outcome has no accounted wire bytes"));
        }
        sort(&mut group.times);
        let mut report = json!({
            "batches": group.times.len(), "http_ms_mean": mean(&group.times),
            "raw_bytes": group.raw, "gzip_bytes": group.wire,
            "source_wire_compression_ratio": group.raw as f64/group.wire as f64,
        });
        for (tail, value) in percentiles(&group.times) {
            report[format!("http_ms_{tail}")] = value;
        }
        summary[outcome] = report;
    }
    Ok(summary)
}

pub(super) struct Evidence {
    pub(super) witnesses: Map<String, Value>,
    pub(super) batches: Map<String, Value>,
    pub(super) window: Window,
}

pub(super) fn summarize(root: &Path, journals: &[PathBuf]) -> Result<Evidence> {
    let mut evidence = Evidence {
        witnesses: Map::new(),
        batches: Map::new(),
        window: None,
    };
    for path in journals {
        let raw = required_bytes(path)?;
        let signal = name(path.parent().ok_or_else(|| invalid("Unscoped journal"))?)?;
        evidence
            .witnesses
            .insert(relative(path, root)?.into(), sha256(&raw).into());
        let batch = source_batches(path, &raw, &mut evidence.window)?;
        if evidence.batches.insert(signal.into(), batch).is_some() {
            return Err(invalid(format!("Duplicate journal for {signal}")));
        }
    }
    Ok(evidence)
}

pub(super) fn verify_fence(
    producer: &Path,
    root: &Path,
    witnesses: &Map<String, Value>,
    required: bool,
) -> Result<()> {
    let path = producer.join("fenced.json");
    let Some(raw) = bytes(&path)? else {
        return if required {
            Err(invalid("Passed case lacks a stopped source fence"))
        } else {
            Ok(())
        };
    };
    let fence = parse(&path, &raw)?;
    if fence["actors_stopped"] != true {
        return Err(invalid("Source fence is incomplete"));
    }
    let histories = field(&fence, "histories")?;
    for signal in ["metrics", "logs", "traces"] {
        let path = producer.join(signal).join("requests.jsonl");
        let key = relative(&path, root)?;
        if witnesses.get(key).and_then(Value::as_str) != Some(text(histories, signal)?) {
            return Err(invalid(format!(
                "Missing or changed fenced {signal} journal"
            )));
        }
    }
    Ok(())
}

pub(super) fn verify_readback(
    producer: &Path,
    root: &Path,
    witnesses: &Map<String, Value>,
    readbacks: &Map<String, Value>,
) -> Result<()> {
    for readback in readbacks.values() {
        if readback["common_projection_passed"] != true {
            continue;
        }
        let mut verified = true;
        for signal in ["metrics", "logs", "traces"] {
            let path = producer.join(signal).join("requests.jsonl");
            let witness = witnesses
                .get(relative(&path, root)?)
                .and_then(Value::as_str);
            let entry = &readback["signals"][signal];
            let counts = &entry["counts"];
            let count = counts["acknowledged_records"].as_u64();
            verified &= witness.is_some()
                && witness == entry["history_sha256"].as_str()
                && entry["complete"] == true
                && count.is_some_and(|count| count > 0)
                && count == counts["acknowledged_present"].as_u64()
                && counts["duplicate_copies_returned_by_query"] == 0
                && ["missing_acknowledged_ids", "unexpected_ids"]
                    .into_iter()
                    .all(|name| counts[name].as_array().is_some_and(Vec::is_empty));
        }
        if verified {
            return Ok(());
        }
    }
    Err(invalid(
        "Passed case lacks a complete independent readback for the fenced journals",
    ))
}

pub(super) fn resource_window(path: &Path, raw: &[u8], kind: &str, window: Window) -> Result<()> {
    let mut lines = raw
        .strip_suffix(b"\n")
        .unwrap_or(raw)
        .split(|byte| *byte == b'\n');
    let header = parse(path, lines.next().unwrap_or_default())?;
    let target = match kind {
        "driver-control" => "driver-case",
        "healthy" => "full-case",
        "ingress-crash" => "ingress-case",
        "control" => "setup-case",
        _ => return Err(invalid("Unknown captured operation")),
    };
    let command = field(&header, "command")?
        .as_array()
        .ok_or_else(|| invalid("Invalid resource command"))?;
    if header["type"] != "environment" || !command.iter().any(|part| part == target) {
        return Err(invalid(
            "Resource command differs from the recorded case kind",
        ));
    }
    if name(path)? != format!("resources-{}.jsonl", uint(&header, "run_id")?) {
        return Err(invalid("Resource name differs from its recorded run ID"));
    }
    if let Some((start, end)) = window {
        let first = lines
            .next()
            .ok_or_else(|| invalid("Resource stream has no samples"))?;
        let last = lines.next_back().unwrap_or(first);
        if stamp(&parse(path, first)?, "utc")? > start || stamp(&parse(path, last)?, "utc")? < end {
            return Err(invalid(
                "Resource capture does not span this case's responses",
            ));
        }
    }
    Ok(())
}
