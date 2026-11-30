use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

type Result<T> = crate::Result<T>;

fn records<T: DeserializeOwned>(path: &Path, mut visit: impl FnMut(T) -> Result<()>) -> Result<()> {
    for (index, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let record = (|| visit(serde_json::from_str(&line?)?))();
        record.map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
    }
    Ok(())
}

fn quantiles(mut values: Vec<u64>) -> Value {
    values.sort_unstable();
    let count = values.len();
    if count == 0 {
        return json!({"count": 0});
    }
    let rank = |numerator: u128| values[((count as u128 * numerator).div_ceil(1000) - 1) as usize];
    json!({
        "count": count, "min": values[0], "max": values[count - 1],
        "unit": "ns", "definition": "nearest rank",
        "p50": rank(500), "p95": rank(950), "p99": rank(990), "p999": rank(999),
    })
}

#[derive(Deserialize)]
struct Batch {
    outcome: String,
    elapsed_ns: Option<u64>,
    events: Option<Box<RawValue>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    order_id: u64,
    customer_id: u64,
    version: u8,
    cents: u64,
    status: String,
    body: String,
    time_ms: u64,
}

#[derive(Default)]
struct ByteCount(u64);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn producer(path: &Path) -> Result<Map<String, Value>> {
    let mut durations = Vec::new();
    let mut latest = HashMap::new();
    let mut events = 0_u64;
    let mut raw = 0_u64;
    let mut compressed = GzEncoder::new(ByteCount::default(), Compression::new(6));
    let mut encoded = Vec::new();
    records(path, |batch: Batch| {
        if batch.outcome != "ack" {
            return Ok(());
        }
        durations.push(batch.elapsed_ns.ok_or("ACK batch lacks elapsed time")?);
        let body = batch.events.ok_or("ACK batch lacks events")?;
        let acknowledged: Vec<Event> = serde_json::from_str(body.get())?;
        events += acknowledged.len() as u64;
        for event in acknowledged {
            if !(1..=3).contains(&event.version)
                || !event.body.is_ascii()
                || !event.status.is_ascii()
            {
                return Err("invalid acknowledged delivery event".into());
            }
            encoded.clear();
            serde_json::to_writer(&mut encoded, &event)?;
            let length = encoded.len() as u64;
            encoded.push(b'\n');
            raw += encoded.len() as u64;
            compressed.write_all(&encoded)?;
            let entry = latest
                .entry(event.order_id)
                .or_insert((event.version, length));
            if event.version > entry.0 {
                *entry = (event.version, length);
            }
        }
        Ok(())
    })?;
    let compressed = compressed.finish()?.0;
    Ok(Map::from_iter([
        (
            "source_event_compressibility".into(),
            json!({
                "method": "gzip level 6, streaming actual ACKed event JSONL; reference corpus metric, not Pinot codec",
                "raw_bytes": raw, "compressed_bytes": compressed,
                "raw_over_compressed": raw as f64 / compressed as f64,
            }),
        ),
        ("acknowledged_events".into(), json!(events)),
        ("acknowledged_entities".into(), json!(latest.len())),
        (
            "ack_batch_latency_nearest_rank".into(),
            quantiles(durations),
        ),
        (
            "logical_latest_json_bytes".into(),
            json!(latest.values().map(|(_, length)| length).sum::<u64>()),
        ),
    ]))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Ok,
    Fail,
}

#[derive(Deserialize)]
struct Read {
    result: Outcome,
    #[serde(default)]
    lagging_entities: u64,
    error: Option<String>,
}

#[derive(Default)]
struct Reads {
    latency_ns: Vec<u64>,
    ok: usize,
    requests: u64,
    max_lagging: u64,
    errors: Vec<String>,
}

fn field(row: &Value, name: &str) -> Result<u64> {
    row[name]
        .as_u64()
        .ok_or_else(|| format!("missing nonnegative integer {name}").into())
}

pub fn reader(path: &Path) -> Result<Value> {
    let mut groups: BTreeMap<&str, Reads> = BTreeMap::new();
    records(path, |row: Value| {
        let (method, requests, elapsed) = match row.get("readback_method") {
            None => ("historical-single-query", 1, field(&row, "query_ns")?),
            Some(method) if method == "primary-key-range-sweep" => {
                let requests = field(&row, "broker_requests")?;
                let pages = field(&row, "readback_pages")?;
                if pages > requests
                    || (row["result"] == "ok" && (requests == 0 || requests != pages))
                {
                    return Err("invalid live readback request/page counts".into());
                }
                (
                    "primary-key-range-sweep",
                    requests,
                    field(&row, "sweep_ns")?,
                )
            }
            _ => return Err("unknown live readback method".into()),
        };
        let observation: Read = serde_json::from_value(row)?;
        let group = groups.entry(method).or_default();
        group.latency_ns.push(elapsed);
        group.ok += usize::from(matches!(observation.result, Outcome::Ok));
        group.requests = group
            .requests
            .checked_add(requests)
            .ok_or("broker request count overflow")?;
        group.max_lagging = group.max_lagging.max(observation.lagging_entities);
        if let Some(error) = observation.error
            && !error.is_empty()
            && group.errors.len() < 3
            && !group.errors.contains(&error)
        {
            group.errors.push(error);
        }
        Ok(())
    })?;

    let summaries: BTreeMap<_, _> = groups
        .into_iter()
        .map(|(method, group)| {
            let (count_name, latency_name) = if method == "primary-key-range-sweep" {
                ("sweeps", "sweep_latency_ns")
            } else {
                ("queries", "query_latency_ns")
            };
            let count = group.latency_ns.len();
            (
                method,
                json!({
                    count_name: count, "broker_requests": group.requests,
                    "ok": group.ok, "fail": count - group.ok,
                    "max_lagging_entities": group.max_lagging,
                    latency_name: quantiles(group.latency_ns), "error_examples": group.errors,
                }),
            )
        })
        .collect();
    Ok(json!({"by_readback_method": summaries}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal(rows: &[Value]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
        file
    }

    #[test]
    fn reader_groups_are_separate() {
        let file = journal(&[
            json!({"result":"ok", "query_ns":900, "lagging_entities":4}),
            json!({"result":"ok", "sweep_ns":100, "lagging_entities":1, "readback_method":"primary-key-range-sweep", "broker_requests":3, "readback_pages":3}),
            json!({"result":"fail", "sweep_ns":200, "error":"native timeout", "readback_method":"primary-key-range-sweep", "broker_requests":2, "readback_pages":1}),
        ]);
        let result = reader(file.path()).unwrap();
        let old = &result["by_readback_method"]["historical-single-query"];
        let paged = &result["by_readback_method"]["primary-key-range-sweep"];
        assert_eq!(old["queries"], 1);
        assert_eq!(old["query_latency_ns"]["max"], 900);
        assert!(paged.get("queries").is_none());
        assert_eq!(paged["sweeps"], 2);
        assert_eq!(paged["broker_requests"], 5);
        assert_eq!(paged["fail"], 1);
        assert_eq!(paged["sweep_latency_ns"]["max"], 200);
        assert_eq!(paged["error_examples"], json!(["native timeout"]));
    }

    #[test]
    fn incomplete_success_and_malformed_counters_are_rejected() {
        for (requests, pages) in [(json!(3), json!(2)), (json!(true), json!(1))] {
            let file = journal(&[
                json!({"result":"ok", "sweep_ns":100, "readback_method":"primary-key-range-sweep", "broker_requests":requests, "readback_pages":pages}),
            ]);
            assert!(reader(file.path()).is_err());
        }
    }
}
