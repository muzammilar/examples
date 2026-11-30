//! Roll up saved cgroup counters without crossing container start epochs.
use super::{Mean, field, integer, invalid, lines, milliseconds, parse, string};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

const PROJECT_PREFIX: &str = "/juicefs-dependency-recovery-";
const NAMES: [&str; 5] = [
    "cpu_ns",
    "read_bytes",
    "write_bytes",
    "rx_bytes",
    "tx_bytes",
];
type Counters = BTreeMap<&'static str, u64>;
type Epoch = (String, String);

fn accumulate(total: &mut u64, value: u64) -> io::Result<()> {
    *total = total
        .checked_add(value)
        .ok_or_else(|| invalid("Resource counter overflow"))?;
    Ok(())
}

fn optional_object<'a>(
    value: Option<&'a Value>,
    name: &str,
) -> io::Result<Option<&'a Map<String, Value>>> {
    match value {
        None => Ok(None),
        Some(Value::Object(value)) => Ok(Some(value)),
        Some(_) => Err(invalid(format!("Expected {name} object"))),
    }
}

fn counters(value: &Map<String, Value>) -> io::Result<Counters> {
    let mut result = Counters::new();
    if let Some(stats) = optional_object(value.get("cpu_stats"), "cpu_stats")?
        && let Some(usage) = optional_object(present(stats, "cpu_usage"), "cpu_usage")?
        && !usage.is_empty()
    {
        let cpu = usage
            .get("total_usage")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("Invalid CPU usage counter"))?;
        result.insert("cpu_ns", cpu);
    }
    if let Some(block) = optional_object(value.get("blkio_stats"), "blkio_stats")?
        && let Some(operations) = present(block, "io_service_bytes_recursive")
    {
        for operation in operations
            .as_array()
            .ok_or_else(|| invalid("Expected block I/O counter array"))?
        {
            let name = match string(operation, "op")?.to_ascii_lowercase().as_str() {
                "read" => "read_bytes",
                "write" => "write_bytes",
                _ => continue,
            };
            accumulate(
                result.entry(name).or_default(),
                integer(operation, "value")?,
            )?;
        }
    }
    if let Some(networks) = optional_object(present(value, "networks"), "networks")? {
        for interface in networks.values() {
            for name in ["rx_bytes", "tx_bytes"] {
                accumulate(result.entry(name).or_default(), integer(interface, name)?)?;
            }
        }
    }
    Ok(result)
}

fn present<'a>(value: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    value.get(name).filter(|field| !field.is_null())
}

fn observed_at(value: &Map<String, Value>) -> io::Result<Option<f64>> {
    match value.get("read") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(timestamp)) if timestamp.is_empty() => Ok(None),
        Some(Value::String(timestamp)) => milliseconds(timestamp).map(Some),
        Some(_) => Err(invalid("Expected resource read timestamp string")),
    }
}

fn memory(value: &Map<String, Value>) -> io::Result<(u64, u64)> {
    let Some(memory) = optional_object(present(value, "memory_stats"), "memory_stats")? else {
        return Ok((0, 0));
    };
    let counter = |value: Option<&Value>, name: &str| {
        value.map_or(Ok(0), |count| {
            count
                .as_u64()
                .ok_or_else(|| invalid(format!("Invalid memory counter: {name}")))
        })
    };
    let stats = optional_object(memory.get("stats"), "memory_stats.stats")?;
    Ok((
        counter(memory.get("usage"), "usage")?,
        counter(stats.and_then(|v| v.get("inactive_file")), "inactive_file")?,
    ))
}

fn role<'a>(actor: &'a Value, config: &'a Value) -> io::Result<&'a str> {
    if let Some(role) = config
        .get("role")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    {
        return Ok(role);
    }
    let name = actor
        .pointer("/names/0")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Missing Docker actor name"))?;
    let name = name.strip_prefix(PROJECT_PREFIX).unwrap_or(name);
    Ok(name.rsplit_once('-').map_or(name, |(prefix, _)| prefix))
}

#[derive(Default)]
struct Rollup {
    epochs: BTreeMap<String, BTreeSet<Epoch>>,
    previous: BTreeMap<Epoch, (f64, Counters)>,
    roles: BTreeMap<String, Counters>,
    totals: Counters,
    charged_mean: Mean,
    charged_peak: Option<u64>,
    working_peak: Option<u64>,
    cpu_mean: Mean,
    cpu_peak: Option<f64>,
    errors: u64,
    rejected_epoch_samples: u64,
}

impl Rollup {
    fn sample(&mut self, row: &Value) -> io::Result<()> {
        let row = row
            .as_object()
            .ok_or_else(|| invalid("Expected resource sample object"))?;
        let Some(actors) = row.get("actors") else {
            return Ok(());
        };
        let actors = actors
            .as_array()
            .ok_or_else(|| invalid("Expected resource actors array"))?;
        let (mut charged, mut working, mut util) = (0, 0, 0.0_f64);
        let mut measured = false;
        for actor in actors {
            if !actor.is_object() {
                return Err(invalid("Expected resource actor object"));
            }
            if actor.get("collector_error").is_some() {
                self.errors += 1;
                continue;
            }
            let Some(stats) = optional_object(actor.get("counters"), "counters")? else {
                self.errors += 1;
                continue;
            };
            let config = field(actor, "configuration")?;
            let current = counters(stats)?;
            let Some(at) = observed_at(stats)?.filter(|_| current.contains_key("cpu_ns")) else {
                self.errors += 1;
                continue;
            };
            let role = role(actor, config)?.to_owned();
            let epoch = (
                string(actor, "id")?.to_owned(),
                string(config, "started_at")?.to_owned(),
            );
            if let Some((old_at, old)) = self.previous.get(&epoch)
                && (at <= *old_at || current["cpu_ns"] < old["cpu_ns"])
            {
                self.errors += 1;
                self.rejected_epoch_samples += 1;
                continue;
            }
            self.epochs
                .entry(role.clone())
                .or_default()
                .insert(epoch.clone());
            let role_totals = self
                .roles
                .entry(role)
                .or_insert_with(|| NAMES.map(|name| (name, 0)).into());
            if let Some((old_at, old)) = self.previous.get(&epoch) {
                let elapsed = at - old_at;
                for (&name, &current_value) in &current {
                    if let Some(delta) = old
                        .get(name)
                        .and_then(|old| current_value.checked_sub(*old))
                    {
                        accumulate(role_totals.entry(name).or_default(), delta)?;
                        accumulate(self.totals.entry(name).or_default(), delta)?;
                        if name == "cpu_ns" && elapsed >= 10.0 {
                            util += delta as f64 / (elapsed * 1e6) * 100.0;
                        }
                    }
                }
            }
            self.previous.insert(epoch, (at, current));
            let (usage, inactive) = memory(stats)?;
            accumulate(&mut charged, usage)?;
            accumulate(&mut working, usage.saturating_sub(inactive))?;
            measured = true;
        }
        if measured {
            self.charged_mean.observe(charged as f64);
            self.charged_peak = Some(self.charged_peak.unwrap_or(0).max(charged));
            self.working_peak = Some(self.working_peak.unwrap_or(0).max(working));
            self.cpu_mean.observe(util);
            self.cpu_peak = Some(self.cpu_peak.unwrap_or(0.0).max(util));
        }
        Ok(())
    }

    fn report(self, environment: Value) -> Value {
        let epochs: BTreeMap<_, _> = self
            .epochs
            .into_iter()
            .map(|(role, epochs)| (role, epochs.len()))
            .collect();
        let mut report = json!({
            "environment": environment,
            "observed_native_deltas": self.totals,
            "per_role_observed_deltas": self.roles,
            "epochs_per_role": epochs,
            "sampled_charged_memory_peak_bytes": self.charged_peak,
            "sampled_charged_memory_mean_bytes": self.charged_mean.value(),
            "sampled_working_set_peak_bytes": self.working_peak,
            "sampled_cpu_mean_percent_one_core_100": self.cpu_mean.value(),
            "sampled_cpu_peak_percent_one_core_100": self.cpu_peak,
            "samples": self.charged_mean.count,
            "collector_errors": self.errors,
            "limitation": "First/last sampling tails and short-lived actors can be missed. Epochs are never subtracted across restart. Tool lifetime counters are separate and overlap sampled data; do not add them.",
            "disk_iops_latency": "Docker API does not expose native service counts/latency on this VM; unavailable",
        });
        if self.rejected_epoch_samples != 0 {
            report["rejected_epoch_samples"] = self.rejected_epoch_samples.into();
        }
        report
    }
}

pub(super) fn summarize(path: &Path) -> io::Result<Value> {
    let mut environment = None;
    let mut rollup = Rollup::default();
    lines(path, |line| {
        let row = parse(line, path)?;
        if environment.is_none() {
            environment = Some(field(&row, "environment")?.clone());
        } else {
            rollup.sample(&row)?;
        }
        Ok(())
    })?;
    Ok(rollup.report(environment.ok_or_else(|| invalid("Missing resource environment"))?))
}
