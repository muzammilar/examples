//! Reduce saved Docker counters within a single observation window.
use chrono::{DateTime, FixedOffset};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, BufRead, Read},
    path::Path,
};

type Result<T> = io::Result<T>;
type Object = Map<String, Value>;
type Counters = BTreeMap<String, u64>;
const MAX_RECORD: u64 = 16 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Object> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("Expected {name} object")))
}

fn optional_object<'a>(value: &'a Object, name: &str) -> Result<Option<&'a Object>> {
    value.get(name).map(|value| object(value, name)).transpose()
}

fn counter(value: &Object, key: &str, default: Option<u64>) -> Result<u64> {
    match value.get(key) {
        Some(value) => value.as_u64(),
        None => default,
    }
    .ok_or_else(|| invalid(format!("Invalid {key} counter")))
}

fn add(total: &mut u64, increment: u64) -> Result<()> {
    *total = total
        .checked_add(increment)
        .ok_or_else(|| invalid("Docker counter total overflow"))?;
    Ok(())
}

struct Sample {
    read: DateTime<FixedOffset>,
    cpu_seconds: f64,
    totals: Counters,
}

fn elapsed(start: DateTime<FixedOffset>, end: DateTime<FixedOffset>) -> f64 {
    // Preserve legacy report arithmetic at normal polling intervals.
    let seconds = end.timestamp_micros() as f64 / 1e6 - start.timestamp_micros() as f64 / 1e6;
    if seconds == 0.0 {
        return end.signed_duration_since(start).as_seconds_f64();
    }
    seconds
}

impl Sample {
    fn parse(stats: &Object, read: DateTime<FixedOffset>) -> Result<Self> {
        let cpu = optional_object(stats, "cpu_stats")?;
        let cpu = cpu
            .map(|cpu| optional_object(cpu, "cpu_usage"))
            .transpose()?
            .flatten();
        let cpu_seconds = cpu
            .map(|cpu| counter(cpu, "total_usage", Some(0)))
            .transpose()?
            .unwrap_or(0) as f64
            / 1e9;
        let mut totals = Counters::from([
            ("network_rx_bytes".into(), 0),
            ("network_tx_bytes".into(), 0),
        ]);
        if let Some(networks) = stats.get("networks").filter(|value| !value.is_null()) {
            for interface in object(networks, "networks")?.values() {
                let interface = object(interface, "network interface")?;
                add(
                    totals.entry("network_rx_bytes".into()).or_default(),
                    counter(interface, "rx_bytes", None)?,
                )?;
                add(
                    totals.entry("network_tx_bytes".into()).or_default(),
                    counter(interface, "tx_bytes", None)?,
                )?;
            }
        }
        if let Some(block) = optional_object(stats, "blkio_stats")? {
            for (key, unit) in [
                ("io_service_bytes_recursive", "bytes"),
                ("io_serviced_recursive", "ios"),
            ] {
                let Some(operations) = block.get(key).filter(|value| !value.is_null()) else {
                    continue;
                };
                let operations = operations
                    .as_array()
                    .ok_or_else(|| invalid("Expected Docker block counter array"))?;
                for operation in operations {
                    let operation = object(operation, "block operation")?;
                    let name = operation
                        .get("op")
                        .and_then(Value::as_str)
                        .ok_or_else(|| invalid("Missing Docker block operation"))?;
                    add(
                        totals
                            .entry(format!("disk_{}_{unit}", name.to_lowercase()))
                            .or_default(),
                        counter(operation, "value", None)?,
                    )?;
                }
            }
        }
        Ok(Self {
            read,
            cpu_seconds,
            totals,
        })
    }
}

struct Actor {
    name: Value,
    configuration: Option<Value>,
    first_read: DateTime<FixedOffset>,
    last: Sample,
    samples: u64,
    peak_memory: u64,
    memory_sum: u64,
    resets: u64,
    cpu_interval: Option<(f64, f64)>,
    cpu_delta: f64,
    deltas: Counters,
}

impl Actor {
    fn new(name: Value, configuration: Option<Value>, sample: Sample, usage: u64) -> Self {
        Self {
            name,
            configuration,
            first_read: sample.read,
            last: sample,
            samples: 1,
            peak_memory: usage,
            memory_sum: usage,
            resets: 0,
            cpu_interval: None,
            cpu_delta: 0.0,
            deltas: Counters::new(),
        }
    }

    fn append(&mut self, configuration: Option<Value>, sample: Sample, usage: u64) -> Result<()> {
        self.samples += 1;
        self.peak_memory = self.peak_memory.max(usage);
        add(&mut self.memory_sum, usage)?;
        if configuration.is_some() {
            self.configuration = configuration;
        }

        let cpu = sample.cpu_seconds - self.last.cpu_seconds;
        if cpu < 0.0 {
            self.resets += 1;
            self.cpu_delta += sample.cpu_seconds;
        } else {
            self.cpu_delta += cpu;
            let elapsed = elapsed(self.last.read, sample.read);
            if elapsed > 0.0 {
                let used = 100.0 * cpu / elapsed;
                let (minimum, maximum) = self.cpu_interval.get_or_insert((used, used));
                *minimum = minimum.min(used);
                *maximum = maximum.max(used);
            }
        }
        for (key, &value) in &sample.totals {
            let Some(previous) = self.last.totals.get(key) else {
                continue;
            };
            let delta = value.checked_sub(*previous).unwrap_or_else(|| {
                self.resets += 1;
                value
            });
            add(self.deltas.entry(key.clone()).or_default(), delta)?;
        }
        self.last = sample;
        Ok(())
    }

    fn report(self) -> Value {
        let elapsed = elapsed(self.first_read, self.last.read);
        let mut last = json!(self.last.totals);
        last["cpu_core_s"] = self.last.cpu_seconds.into();
        let mut deltas = json!(self.deltas);
        if self.samples > 1 {
            deltas["cpu_core_s"] = self.cpu_delta.into();
        }
        let mut result = json!({
            "name":self.name,"samples":self.samples,"peak_memory_bytes":self.peak_memory,
            "observed_s":elapsed,"sampled_mean_memory_bytes":self.memory_sum as f64 / self.samples as f64,
            "container_lifetime_counters_at_last_sample":last,"counter_deltas":deltas,
        });
        if let Some(config) = self.configuration {
            result["configuration"] = config;
        }
        if self.resets > 0 {
            result["counter_resets"] = self.resets.into();
        }
        if let Some((low, high)) = self.cpu_interval {
            result["cpu_utilization_pct_one_core_min"] = low.into();
            result["cpu_utilization_pct_one_core_max"] = high.into();
        }
        if elapsed > 0.0 {
            result["cpu_utilization_pct_one_core_average"] =
                (100.0 * self.cpu_delta / elapsed).into();
        }
        result
    }
}

/// Summarize one immutable JSONL stream with optional comma-separated phase prefixes.
pub fn reduce(path: &Path, mut input: impl BufRead, phase_prefix: Option<&str>) -> Result<Value> {
    let mut environment = None;
    let mut actor_index = HashMap::<String, usize>::new();
    let mut actors = Vec::<Actor>::new();
    let (mut peak, mut sum, mut samples) = (0_u64, 0_u64, 0_u64);
    let mut rejected_stale = 0_u64;
    let mut line = Vec::new();
    let mut row_number = 0;
    loop {
        line.clear();
        let size = (&mut input)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        row_number += 1;
        if size as u64 > MAX_RECORD {
            return Err(invalid(format!(
                "Oversized resource row {}:{row_number}",
                path.display()
            )));
        }
        let row: Value = serde_json::from_slice(&line)
            .map_err(|error| invalid(format!("{}:{row_number}: {error}", path.display())))?;
        let kind = row["type"]
            .as_str()
            .ok_or_else(|| invalid("Resource row lacks a type"))?;
        if kind == "environment" {
            if row_number != 1 {
                return Err(invalid(
                    "Resource window must start with one environment row",
                ));
            }
            environment = Some(row);
            continue;
        }
        if kind != "resources" || environment.is_none() {
            return Err(invalid(
                "Expected a resource sample after the environment row",
            ));
        }
        if let Some(prefixes) = phase_prefix {
            let phase = row["phase"]
                .as_str()
                .ok_or_else(|| invalid("Filtered resource row lacks a phase"))?;
            if !prefixes.split(',').any(|prefix| phase.starts_with(prefix)) {
                continue;
            }
        }
        let present = row["actors"]
            .as_array()
            .ok_or_else(|| invalid("Resource row lacks actors"))?;
        let mut memory = 0;
        let mut observed = false;
        let rejected_before = rejected_stale;
        for actor in present {
            let actor = object(actor, "actor")?;
            let Some(stats) = optional_object(actor, "counters")? else {
                continue;
            };
            let stamp = stats
                .get("read")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Missing counter read time"))?;
            // Docker returns its zero time when a container has no stats.
            if stamp == "0001-01-01T00:00:00Z" {
                add(&mut rejected_stale, 1)?;
                continue;
            }
            let id = actor
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Resource actor lacks ID"))?;
            let read = DateTime::parse_from_rfc3339(stamp).map_err(io::Error::other)?;
            let index = actor_index.get(id).copied();
            if index.is_some_and(|index| read <= actors[index].last.read) {
                add(&mut rejected_stale, 1)?;
                continue;
            }
            let usage = optional_object(stats, "memory_stats")?
                .map(|stats| counter(stats, "usage", Some(0)))
                .transpose()?
                .unwrap_or(0);
            let configuration = actor.get("configuration").cloned();
            let sample = Sample::parse(stats, read)?;
            if let Some(index) = index {
                actors[index].append(configuration, sample, usage)?;
            } else {
                let name = actor
                    .get("names")
                    .and_then(Value::as_array)
                    .and_then(|names| names.first())
                    .cloned()
                    .ok_or_else(|| invalid("Resource actor lacks a name"))?;
                actor_index.insert(id.into(), actors.len());
                actors.push(Actor::new(name, configuration, sample, usage));
            }
            add(&mut memory, usage)?;
            observed = true;
        }
        if !observed && rejected_stale != rejected_before {
            continue;
        }
        samples += 1;
        add(&mut sum, memory)?;
        peak = peak.max(memory);
    }
    let evidence = path
        .to_str()
        .ok_or_else(|| invalid("Resource path must be UTF-8"))?;
    let mut report = json!({
        "evidence": evidence,"phase_prefix":phase_prefix,
        "environment": environment.ok_or_else(|| invalid("Missing resource environment"))?,
        "sampled_aggregate_memory_peak_bytes":peak,
        "sampled_aggregate_memory_mean_bytes":(samples != 0).then(|| sum as f64 / samples as f64),
        "actors":actors.into_iter().map(Actor::report).collect::<Vec<_>>(),
        "limits":[
            "Sample-window deltas exclude startup and exit outside observation. Decreasing counters are treated as restarts and the new counter is accumulated; reset intervals have no CPU utilization estimate.",
            "Short-lived actors may be missed; use native pre-exit cgroup counters as well.",
            "CPU utilization is interval-average percent of one core; short spikes may be missed.",
            "Docker disk bytes are not device I/O latency; absent counters are unavailable, not zero.",
        ],
    });
    if rejected_stale != 0 {
        report["rejected_stale_samples"] = rejected_stale.into();
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
