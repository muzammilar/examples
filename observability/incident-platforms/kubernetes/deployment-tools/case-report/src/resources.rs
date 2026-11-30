//! Reconcile container counters within the same runtime identity.
use crate::{invalid, quantiles, rows};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Row {
    Sample {
        monotonic_ns: u64,
        actors: Vec<Actor>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Actor {
    image_id: String,
    container_id: Option<String>,
    counters: Counters,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Counters {
    unavailable: Vec<String>,
    #[serde(rename = "cpu.stat")]
    cpu: Vec<String>,
    #[serde(rename = "memory.current")]
    memory: Vec<String>,
    #[serde(rename = "io.stat")]
    io: Vec<String>,
}

fn counter(value: &str) -> io::Result<u64> {
    value
        .parse()
        .map_err(|error| invalid(format!("Invalid native counter {value:?}: {error}")))
}

impl Counters {
    fn quantities(&self) -> io::Result<(u64, u64, BTreeMap<String, u64>)> {
        let mut cpu_fields = BTreeMap::new();
        for line in &self.cpu {
            let mut parts = line.split_whitespace();
            match (parts.next(), parts.next(), parts.next()) {
                (Some(key), Some(value), None) => {
                    cpu_fields.insert(key, value);
                }
                _ => return Err(invalid("Malformed cpu.stat line")),
            }
        }
        let cpu = counter(
            cpu_fields
                .get("usage_usec")
                .ok_or_else(|| invalid("Missing usage_usec"))?,
        )?;
        let memory = counter(
            self.memory
                .first()
                .ok_or_else(|| invalid("Missing memory.current"))?,
        )?;
        let mut disk = BTreeMap::<String, u64>::new();
        for device in &self.io {
            for field in device.split_whitespace().skip(1) {
                let (name, value) = field
                    .split_once('=')
                    .ok_or_else(|| invalid("Malformed io.stat field"))?;
                let total = disk.entry(name.to_owned()).or_default();
                *total = total
                    .checked_add(counter(value)?)
                    .ok_or_else(|| invalid("Device counter overflow"))?;
            }
        }
        Ok((cpu, memory, disk))
    }
}

struct Previous {
    time: u64,
    cpu: u64,
    disk: BTreeMap<String, u64>,
}

pub(super) fn summarize(path: &Path) -> io::Result<Value> {
    let rows = rows(path)?.ok_or_else(|| invalid("Missing saved resource journal"))?;
    let mut previous = BTreeMap::<String, Previous>::new();
    let (mut cpu, mut memory) = (Vec::new(), Vec::new());
    let mut totals = BTreeMap::new();
    let (mut unavailable, mut images) = (BTreeSet::new(), BTreeSet::new());
    for row in rows {
        let Row::Sample {
            monotonic_ns,
            actors,
        } = row
        else {
            continue;
        };
        let mut aggregate = None::<u64>;
        for actor in actors {
            images.insert(actor.image_id);
            let stats = actor.counters;
            if !stats.unavailable.is_empty() {
                unavailable.extend(stats.unavailable);
                continue;
            }
            if stats.cpu.is_empty() || stats.memory.is_empty() {
                unavailable.insert("CPU or memory counter absent".into());
                continue;
            }
            if stats.io.is_empty() {
                unavailable.insert("No device I/O attribution for some containers".into());
            }
            let (cpu_usage, memory_usage, disk) = stats.quantities()?;
            aggregate = Some(
                aggregate
                    .unwrap_or_default()
                    .checked_add(memory_usage)
                    .ok_or_else(|| invalid("Aggregate memory counter overflow"))?,
            );
            let id = actor
                .container_id
                .ok_or_else(|| invalid("Missing observed container ID"))?;
            if let Some(old) = previous.get(&id) {
                let elapsed = monotonic_ns
                    .checked_sub(old.time)
                    .filter(|elapsed| *elapsed > 0)
                    .ok_or_else(|| {
                        invalid("Nonmonotonic counters within one container identity")
                    })?;
                let cpu_seconds = cpu_usage
                    .checked_sub(old.cpu)
                    .ok_or_else(|| invalid("Nonmonotonic counters within one container identity"))?
                    as f64
                    / 1e6;
                cpu.push(cpu_seconds / (elapsed as f64 / 1e9) * 100.0);
                *totals.entry("cpu_core_seconds".to_owned()).or_insert(0.0) += cpu_seconds;
                for (key, current) in &disk {
                    let delta = current
                        .checked_sub(old.disk.get(key).copied().unwrap_or(0))
                        .ok_or_else(|| invalid("Device I/O counter reset within one identity"))?;
                    *totals.entry(key.clone()).or_insert(0.0) += delta as f64;
                }
            }
            previous.insert(
                id,
                Previous {
                    time: monotonic_ns,
                    cpu: cpu_usage,
                    disk,
                },
            );
        }
        memory.extend(aggregate.map(|bytes| bytes as f64));
    }
    Ok(json!({
        "cpu_pct_one_core_per_container_interval": quantiles(&mut cpu),
        "aggregate_sampled_memory_bytes": quantiles(&mut memory),
        "sampled_counter_deltas": totals, "image_ids": images, "unavailable": unavailable,
        "scope": "All example namespace actors, not host overhead; same-container deltas only; excludes time before first/after last sample and restart gaps. Device counters are not proof of physical media I/O.",
    }))
}
