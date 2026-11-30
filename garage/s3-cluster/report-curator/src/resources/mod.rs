//! Reduce recorded CPU, memory and block I/O counters without querying Docker.
use chrono::DateTime;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

type Counters = BTreeMap<String, u64>;
type Result<T> = io::Result<T>;
const MAX_ROW: u64 = 16 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| invalid(format!("Missing resource field {key}")))
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("Expected resource array"))
}

fn integer(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| invalid("Expected nonnegative resource count"))
}

fn optional_object<'a>(value: &'a Value, key: &str) -> Result<Option<&'a Map<String, Value>>> {
    value
        .get(key)
        .map(|value| {
            value
                .as_object()
                .ok_or_else(|| invalid(format!("Expected {key} object")))
        })
        .transpose()
}

fn add(total: &mut u64, value: u64) -> Result<()> {
    *total = total
        .checked_add(value)
        .ok_or_else(|| invalid("Resource counter overflow"))?;
    Ok(())
}

struct Sample {
    timestamp_us: i64,
    cpu: f64,
    disk: Counters,
}

impl Sample {
    fn parse(stats: &Value) -> Result<Self> {
        let stamp = field(stats, "read")?
            .as_str()
            .ok_or_else(|| invalid("Invalid Docker resource timestamp"))?;
        let timestamp_us = DateTime::parse_from_rfc3339(stamp)
            .map_err(|e| invalid(e.to_string()))?
            .timestamp_micros();
        let usage = optional_object(stats, "cpu_stats")?.and_then(|cpu| cpu.get("cpu_usage"));
        let total = match usage {
            None => 0,
            Some(usage) => usage
                .as_object()
                .ok_or_else(|| invalid("Expected cpu_usage object"))?
                .get("total_usage")
                .map(integer)
                .transpose()?
                .unwrap_or(0),
        };
        let cpu = total as f64 / 1e9;
        let mut disk = Counters::new();
        if let Some(block) = optional_object(stats, "blkio_stats")? {
            for (key, unit) in [
                ("io_service_bytes_recursive", "bytes"),
                ("io_serviced_recursive", "ios"),
            ] {
                let Some(rows) = block.get(key).filter(|rows| !rows.is_null()) else {
                    continue;
                };
                for row in array(rows)? {
                    let op = field(row, "op")?
                        .as_str()
                        .ok_or_else(|| invalid("Invalid Docker disk counter operation"))?;
                    add(
                        disk.entry(format!("disk_{}_{unit}", op.to_lowercase()))
                            .or_default(),
                        integer(field(row, "value")?)?,
                    )?;
                }
            }
        }
        Ok(Self {
            timestamp_us,
            cpu,
            disk,
        })
    }
}

struct Actor {
    name: Value,
    samples: u64,
    peak: u64,
    configuration: Option<Value>,
    last: Sample,
    resets: u64,
    cpu_delta: f64,
    cpu_utilization: Option<(f64, f64)>,
    disk_deltas: Counters,
}

impl Actor {
    fn new(name: Value, sample: Sample, memory: u64, configuration: Option<Value>) -> Self {
        Self {
            name,
            samples: 1,
            peak: memory,
            configuration,
            last: sample,
            resets: 0,
            cpu_delta: 0.0,
            cpu_utilization: None,
            disk_deltas: Counters::new(),
        }
    }

    fn update(&mut self, sample: Sample, memory: u64, configuration: Option<Value>) -> Result<()> {
        self.samples += 1;
        self.peak = self.peak.max(memory);
        if configuration.is_some() {
            self.configuration = configuration;
        }
        let delta = sample.cpu - self.last.cpu;
        if delta < 0.0 {
            self.resets += 1;
            self.cpu_delta += sample.cpu;
        } else {
            self.cpu_delta += delta;
            let elapsed = sample.timestamp_us as f64 / 1e6 - self.last.timestamp_us as f64 / 1e6;
            if elapsed > 0.0 {
                let percent = 100.0 * delta / elapsed;
                let (low, high) = self.cpu_utilization.get_or_insert((percent, percent));
                *low = low.min(percent);
                *high = high.max(percent);
            }
        }
        for (key, &value) in &sample.disk {
            let Some(previous) = self.last.disk.get(key) else {
                continue;
            };
            let delta = value.checked_sub(*previous).unwrap_or_else(|| {
                self.resets += 1;
                value
            });
            add(self.disk_deltas.entry(key.clone()).or_default(), delta)?;
        }
        self.last = sample;
        Ok(())
    }

    fn report(self) -> Value {
        let mut deltas = json!(self.disk_deltas);
        if self.samples > 1 {
            deltas["cpu_core_s"] = self.cpu_delta.into();
        }
        let mut result = json!({"name":self.name,"samples":self.samples,"peak_memory_bytes":self.peak,"counter_deltas":deltas});
        if let Some(config) = self.configuration {
            result["configuration"] = config;
        }
        if self.resets > 0 {
            result["counter_resets"] = self.resets.into();
        }
        if let Some((low, high)) = self.cpu_utilization {
            result["cpu_utilization_pct_one_core_min"] = low.into();
            result["cpu_utilization_pct_one_core_max"] = high.into();
        }
        result
    }
}

pub(super) fn report(path: &Path) -> Result<Value> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("Expected a regular resource journal"));
    }
    reduce(path, BufReader::new(File::open(path)?))
}

fn reduce(path: &Path, mut reader: impl BufRead) -> Result<Value> {
    let mut environment = None;
    let mut indices = HashMap::<String, usize>::new();
    let mut actors = Vec::<Actor>::new();
    let mut peak = 0_u64;
    let mut rejected_stale = 0_u64;
    let mut line = Vec::new();
    let mut row_number = 0;
    loop {
        line.clear();
        let size = (&mut reader)
            .take(MAX_ROW + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        row_number += 1;
        if size as u64 > MAX_ROW {
            return Err(invalid(format!(
                "Oversized resource row {}:{row_number}",
                path.display()
            )));
        }
        let row: Value = serde_json::from_slice(&line)
            .map_err(|e| invalid(format!("{}:{row_number}: {e}", path.display())))?;
        let kind = field(&row, "type")?
            .as_str()
            .ok_or_else(|| invalid("Expected resource row type"))?;
        if kind == "environment" {
            if row_number != 1 {
                return Err(invalid("Unexpected additional resource environment"));
            }
            environment = Some(row);
            continue;
        }
        if environment.is_none() || kind != "resources" {
            return Err(invalid("Expected a resource sample after the environment"));
        }
        let mut aggregate = 0;
        for actor in array(field(&row, "actors")?)? {
            if !actor.is_object() {
                return Err(invalid("Expected resource actor object"));
            }
            if optional_object(actor, "counters")?.is_none() {
                continue;
            }
            let counters = &actor["counters"];
            if counters.get("read").and_then(Value::as_str) == Some("0001-01-01T00:00:00Z") {
                rejected_stale += 1;
                continue;
            }
            let memory = optional_object(counters, "memory_stats")?
                .and_then(|memory| memory.get("usage"))
                .map(integer)
                .transpose()?
                .unwrap_or(0);
            let id = field(actor, "id")?
                .as_str()
                .ok_or_else(|| invalid("Expected Docker actor ID"))?;
            let configuration = actor.get("configuration").cloned();
            let sample = Sample::parse(counters)?;
            if let Some(index) = indices.get(id) {
                if sample.timestamp_us <= actors[*index].last.timestamp_us {
                    rejected_stale += 1;
                    continue;
                }
                actors[*index].update(sample, memory, configuration)?;
            } else {
                let name = array(field(actor, "names")?)?
                    .first()
                    .ok_or_else(|| invalid("Missing Docker actor name"))?;
                indices.insert(id.into(), actors.len());
                actors.push(Actor::new(name.clone(), sample, memory, configuration));
            }
            add(&mut aggregate, memory)?;
        }
        peak = peak.max(aggregate);
    }
    let evidence = path
        .to_str()
        .ok_or_else(|| invalid("Resource journal path must be UTF-8"))?;
    let mut result = json!({
        "evidence":evidence,
        "environment":environment.ok_or_else(|| invalid("Missing resource environment"))?,
        "sampled_aggregate_memory_peak_bytes":peak,
        "actors":actors.into_iter().map(Actor::report).collect::<Vec<_>>(),
        "limits":[
            "Sample-window deltas exclude startup and exit outside observation. A decreasing counter with an advancing timestamp is treated as a reset. The new counter is accumulated and CPU utilization is unavailable for a CPU reset interval.",
            "Short-lived actors may be missed; use native pre-exit cgroup counters as well.",
            "CPU utilization is interval-average percent of one core; short spikes may be missed.",
            "Docker disk bytes are not device I/O latency; absent counters are unavailable, not zero.",
        ],
    });
    if rejected_stale != 0 {
        result["rejected_stale_samples"] = rejected_stale.into();
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
