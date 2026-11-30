use super::{Result, Stamp, bytes, directories, field, invalid, parse, sha256, stamp, text, uint};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::Path};

const PERCENTILES: [(&str, f64); 4] =
    [("p50", 50.0), ("p95", 95.0), ("p99", 99.0), ("p99.9", 99.9)];

fn visit(path: &Path, raw: &[u8], mut row: impl FnMut(Value) -> Result<()>) -> Result<()> {
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    if body.is_empty() {
        return Ok(());
    }
    for line in body.split(|byte| *byte == b'\n') {
        row(parse(path, line)?)?;
    }
    Ok(())
}

fn percentiles(values: &mut [f64]) -> Map<String, Value> {
    values.sort_unstable_by(f64::total_cmp);
    PERCENTILES
        .iter()
        .map(|(key, p)| {
            let index = ((values.len() as f64 * p / 100.0).ceil() as usize).saturating_sub(1);
            (key.to_string(), values[index].into())
        })
        .collect()
}

pub(super) fn compact_ids(counts: &mut Map<String, Value>, key: &str) -> Result<()> {
    let Some(ids) = counts.get(key).filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let ids = ids
        .as_array()
        .ok_or_else(|| invalid("Expected an ID array"))?;
    let mut ranges: Vec<[u64; 2]> = Vec::new();
    for id in ids {
        let id = id
            .as_u64()
            .ok_or_else(|| invalid("Invalid reconciled ID"))?;
        if ids.len() <= 100 {
            continue;
        }
        let end = id
            .checked_add(1)
            .ok_or_else(|| invalid("Reconciled ID overflow"))?;
        if let Some(range) = ranges.last_mut()
            && range[1] == id
        {
            range[1] = end;
        } else {
            ranges.push([id, end]);
        }
    }
    if ids.len() > 100 {
        counts.insert(format!("{key}_count"), ids.len().into());
        counts.insert(
            format!("{key}_ranges_start_inclusive_end_exclusive"),
            json!(ranges),
        );
        counts.remove(key);
    }
    Ok(())
}

pub(super) fn reader(path: &Path, raw: &[u8]) -> Result<Value> {
    let mut samples = BTreeMap::<String, Vec<f64>>::new();
    visit(path, raw, |row| {
        let key = format!(
            "{}:{}:{}",
            text(&row, "signal")?,
            text(&row, "kind")?,
            text(&row, "result")?
        );
        let ms = field(&row, "query_ms")?
            .as_f64()
            .ok_or_else(|| invalid("Invalid native reader duration"))?;
        samples.entry(key).or_default().push(ms);
        Ok(())
    })?;
    let counts: Map<_, _> = samples
        .iter()
        .map(|(key, values)| (key.to_owned(), values.len().into()))
        .collect();
    let query_ms: Map<_, _> = samples
        .into_iter()
        .map(|(key, mut values)| (key, percentiles(&mut values).into()))
        .collect();
    Ok(json!({
        "history_sha256": sha256(raw),
        "counts": counts,
        "scope": "Sampled direct native data reads, independent of the UI/API",
        "query_ms": query_ms,
    }))
}

#[derive(Default)]
struct Batch {
    durations: Vec<f64>,
    raw: u64,
    wire: u64,
}

type Window = Option<(Stamp, Stamp)>;

pub(super) fn batches(telemetry: &Path) -> Result<(Value, Window)> {
    let mut summaries = Map::new();
    let mut window: Window = None;
    for directory in directories(telemetry)? {
        let path = directory.join("requests.jsonl");
        let Some(raw) = bytes(&path)? else { continue };
        let mut groups = BTreeMap::<String, Batch>::new();
        visit(&path, &raw, |row| {
            if text(&row, "event")? != "response" {
                return Ok(());
            }
            let group = groups.entry(text(&row, "outcome")?.into()).or_default();
            let ms = match row.get("http_ms") {
                Some(value) => value
                    .as_f64()
                    .ok_or_else(|| invalid("Invalid HTTP batch duration"))?,
                None => 0.0,
            };
            group.durations.push(ms);
            group.raw = group
                .raw
                .checked_add(uint(&row, "raw_bytes")?)
                .ok_or_else(|| invalid("Logical byte total overflow"))?;
            group.wire = group
                .wire
                .checked_add(uint(&row, "wire_bytes")?)
                .ok_or_else(|| invalid("Wire byte total overflow"))?;
            let start = stamp(text(&row, "started_at")?)?;
            let end = stamp(text(&row, "ended_at")?)?;
            if end < start {
                return Err(invalid("Batch completes before it starts"));
            }
            window = Some(match window {
                Some((earliest, latest)) => (earliest.min(start), latest.max(end)),
                None => (start, end),
            });
            Ok(())
        })?;
        let mut result = json!({
            "history_sha256": sha256(&raw),
            "scope": "HTTP batch admission ms; not per-record durable commit",
        });
        for (outcome, mut group) in groups {
            if group.wire == 0 {
                return Err(invalid("HTTP outcome has no accounted wire bytes"));
            }
            let mut summary = json!({
                "batches": group.durations.len(),
                "raw_bytes": group.raw,
                "gzip_bytes": group.wire,
                "protobuf_gzip_ratio": group.raw as f64 / group.wire as f64,
            });
            for (name, value) in percentiles(&mut group.durations) {
                summary[format!("http_ms_{name}")] = value;
            }
            result[outcome] = summary;
        }
        let name = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("Invalid source signal directory"))?;
        summaries.insert(name.into(), result);
    }
    Ok((summaries.into(), window))
}

pub(super) fn check_resource_window(
    path: &Path,
    body: &[u8],
    kind: &str,
    window: Window,
) -> Result<()> {
    let mut lines = body
        .strip_suffix(b"\n")
        .unwrap_or(body)
        .split(|byte| *byte == b'\n');
    let header = parse(path, lines.next().unwrap_or_default())?;
    let command = field(&header, "command")?
        .as_array()
        .ok_or_else(|| invalid("Invalid resource command"))?;
    let case = if kind == "control" {
        "up-case".into()
    } else {
        format!("{kind}-case")
    };
    if header["type"] != "environment" || !command.iter().any(|arg| arg == &case) {
        return Err(invalid("Resource capture command differs from case kind"));
    }
    let file = format!("resources-{}.jsonl", uint(&header, "run_id")?);
    if path.file_name().and_then(|name| name.to_str()) != Some(file.as_str()) {
        return Err(invalid("Resource capture filename differs from its run ID"));
    }
    if let Some((start, end)) = window {
        let first = lines
            .next()
            .ok_or_else(|| invalid("Missing samples in resource capture"))?;
        let last = lines.next_back().unwrap_or(first);
        let first = parse(path, first)?;
        let last = parse(path, last)?;
        if stamp(text(&first, "utc")?)? > start || stamp(text(&last, "utc")?)? < end {
            return Err(invalid(
                "Resource capture does not span this case's HTTP responses",
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_fence(telemetry: &Path, batches: &Value, required: bool) -> Result<()> {
    let path = telemetry.join("fenced.json");
    let Some(raw) = bytes(&path)? else {
        return if required {
            Err(invalid("Passed case lacks a source fence"))
        } else {
            Ok(())
        };
    };
    let fence = parse(&path, &raw)?;
    if fence["actors_stopped"] != true {
        return Err(invalid("Incomplete source fence"));
    }
    let histories = field(&fence, "histories")?;
    for signal in ["metrics", "logs", "traces"] {
        let recorded = text(histories, signal)?;
        if batches[signal]["history_sha256"] != recorded {
            return Err(invalid(format!(
                "Missing or changed fenced {signal} journal"
            )));
        }
    }
    Ok(())
}
