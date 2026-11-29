use crate::evidence::*;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
pub fn counters(text: &str) -> Result<BTreeMap<String, i128>> {
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        ensure!(
            fields.len() == 2 && !out.contains_key(fields[0]),
            "Malformed/duplicate CPU counter"
        );
        let value = fields[1].parse()?;
        ensure!(value >= 0, "Negative native counter");
        out.insert(fields[0].into(), value);
    }
    Ok(out)
}
pub fn io(text: &str) -> Result<BTreeMap<String, BTreeMap<String, i128>>> {
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let name = fields.next().unwrap();
        let parts = name.split(':').collect::<Vec<_>>();
        ensure!(
            parts.len() == 2
                && parts
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                && !out.contains_key(name),
            "Malformed/duplicate I/O device"
        );
        let mut values = BTreeMap::new();
        for field in fields {
            let (key, value) = field.split_once('=').context("I/O counter separator")?;
            ensure!(
                !key.is_empty() && !values.contains_key(key),
                "Malformed/duplicate I/O counter"
            );
            let value = value.parse()?;
            ensure!(value >= 0, "Negative native I/O counter");
            values.insert(key.into(), value);
        }
        out.insert(name.into(), values);
    }
    Ok(out)
}
fn difference(a: &BTreeMap<String, i128>, b: &BTreeMap<String, i128>) -> Result<Value> {
    ensure!(a.keys().eq(b.keys()), "Counter fields changed");
    let mut out = serde_json::Map::new();
    for (key, value) in a {
        let delta = b[key] - value;
        ensure!(delta >= 0, "Backend counters reset within verified epoch");
        out.insert(key.clone(), json!(u64::try_from(delta)?));
    }
    Ok(Value::Object(out))
}
pub fn backend_deltas(before: &Value, after: &Value) -> Result<Value> {
    let seconds = (integer(after, "at_ns")?
        .checked_sub(integer(before, "at_ns")?)
        .context("Decreasing observation clock")?) as f64
        / 1e9;
    ensure!(seconds > 0.0, "Non-positive backend observation window");
    let mut result = json!({"observed_s":seconds,"counter_epoch_verified":false});
    let a = &before["counter_epoch"];
    let b = &after["counter_epoch"];
    let complete = |epoch: &Value| {
        epoch.is_object()
            && ["pod_uid", "container_id", "started_at"]
                .iter()
                .all(|k| epoch[k].as_str().is_some_and(|v| !v.is_empty()))
            && epoch["restart_count"].as_u64().is_some()
    };
    let reason = if !complete(a) || !complete(b) {
        Some("Container counter identity unavailable in historical snapshots")
    } else if a != b
        || before["counter_epoch_after_capture"] != *a
        || after["counter_epoch_after_capture"] != *b
    {
        Some("Container counter epoch changed or was not verified across capture")
    } else {
        None
    };
    if let Some(reason) = reason {
        result["unavailable"] = json!(reason);
        result["raw_counters"] = json!({"before":{"cpu.stat":before["cpu.stat"],"io.stat":before["io.stat"]},"after":{"cpu.stat":after["cpu.stat"],"io.stat":after["io.stat"]}});
        return Ok(result);
    }
    result["counter_epoch_verified"] = json!(true);
    result["counters"] = json!({});
    for name in ["cpu.stat", "io.stat"] {
        let texts = [before[name].as_str(), after[name].as_str()];
        if !texts
            .iter()
            .all(|v| v.is_some_and(|v| !v.trim().is_empty()))
        {
            result["counters"][name] = json!({"unavailable":"Counter data missing or empty"});
            continue;
        }
        if name == "cpu.stat" {
            let a = counters(texts[0].unwrap())?;
            let b = counters(texts[1].unwrap())?;
            result["counters"][name] = if a.keys().eq(b.keys()) {
                difference(&a, &b)?
            } else {
                json!({"unavailable":"CPU counter fields changed"})
            };
        } else {
            let a = io(texts[0].unwrap())?;
            let b = io(texts[1].unwrap())?;
            if !a.keys().eq(b.keys())
                || a.iter()
                    .any(|(k, v)| v.is_empty() || b[k].is_empty() || !v.keys().eq(b[k].keys()))
            {
                result["counters"][name] =
                    json!({"unavailable":"I/O device identities or counter fields changed/empty"});
            } else {
                let mut counters = serde_json::Map::new();
                let mut rates = serde_json::Map::new();
                for (device, values) in a {
                    let delta = difference(&values, &b[&device])?;
                    let rate = delta
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| (k.clone(), json!(v.as_u64().unwrap() as f64 / seconds)))
                        .collect::<serde_json::Map<_, _>>();
                    counters.insert(device.clone(), delta);
                    rates.insert(device, Value::Object(rate));
                }
                result["counters"][name] = Value::Object(counters);
                result["io_per_s"] = Value::Object(rates);
            }
        }
    }
    Ok(result)
}
pub fn summary(values: &[f64]) -> Result<Value> {
    ensure!(
        !values.is_empty() && values.iter().all(|v| v.is_finite()),
        "Missing/non-finite samples"
    );
    let mut sum = 0.0;
    let mut correction = 0.0;
    for &value in values {
        let next = sum + value;
        correction += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    Ok(
        json!({"samples":values.len(),"min":values.iter().copied().fold(f64::INFINITY,f64::min),"max":values.iter().copied().fold(f64::NEG_INFINITY,f64::max),"mean":(sum+correction)/values.len() as f64}),
    )
}
pub fn resources(path: &std::path::Path) -> Result<Value> {
    let mut actors: BTreeMap<String, (String, BTreeMap<String, Vec<f64>>)> = BTreeMap::new();
    let mut errors = 0;
    let mut order = Vec::new();
    for line in text(path)?.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row.get("error").is_some() {
            errors += 1;
        }
        for pod in row["pods"].as_array().into_iter().flatten() {
            let uid = string(&pod["podRef"], "uid")?;
            let name = string(&pod["podRef"], "name")?;
            if !actors.contains_key(uid) {
                order.push(uid.to_owned());
            }
            let actor = actors
                .entry(uid.into())
                .or_insert_with(|| (name.into(), BTreeMap::new()));
            for container in pod["containers"]
                .as_array()
                .context("Sampled Pod containers")?
            {
                for (name, value) in [
                    (
                        "cpu_pct_one_core",
                        container["cpu"]["usageNanoCores"].as_f64().map(|v| v / 1e7),
                    ),
                    (
                        "memory_usage_bytes",
                        container["memory"]["usageBytes"].as_f64(),
                    ),
                    (
                        "working_set_bytes",
                        container["memory"]["workingSetBytes"].as_f64(),
                    ),
                ] {
                    if let Some(value) = value {
                        actor.1.entry(name.into()).or_default().push(value);
                    }
                }
            }
        }
    }
    let mut output = Vec::new();
    for uid in order {
        let (name, metrics) = actors.remove(&uid).unwrap();
        let mut actor = json!({"name":name});
        for (key, values) in metrics {
            actor[&key] = summary(&values)?;
        }
        output.push(actor);
    }
    Ok(
        json!({"actors":output,"sampling_errors":errors,"scope":"Per-container kubelet interval estimates; short-lived actors can be missed, so native pre-exit cgroup counters are also included. Not synchronized aggregate peaks."}),
    )
}
