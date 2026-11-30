//! Native gauges and interval-bounded per-device counters. Missing is not zero.
use crate::{Result, cluster::Lab, state};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub fn epoch(pod: &Value) -> Result<Value> {
    let statuses = pod["status"]["containerStatuses"]
        .as_array()
        .ok_or("Container status")?;
    if statuses.len() != 1 {
        return Err("Expected one explicit native container".into());
    }
    let v = &statuses[0];
    for field in [
        v["containerID"].as_str(),
        v["state"]["running"]["startedAt"].as_str(),
        pod["metadata"]["uid"].as_str(),
    ] {
        if field.is_none_or(str::is_empty) {
            return Err("Native running container epoch missing".into());
        }
    }
    let value = json!({"pod_uid":pod["metadata"]["uid"],"container_id":v["containerID"],"restart_count":v["restartCount"],"started_at":v["state"]["running"]["startedAt"]});
    if !valid_epoch(&value) {
        return Err("Native running container epoch is incomplete or mistyped".into());
    }
    Ok(value)
}
pub fn snapshot(lab: &Lab) -> Result<Value> {
    let started = state::now()?;
    let all: Value = serde_json::from_str(&lab.kube(&["get", "pods", "-o", "json"], None, 30)?)?;
    let mut actors = serde_json::Map::new();
    for pod in all["items"].as_array().ok_or("Native pods")? {
        if pod["status"]["phase"] != "Running"
            || pod["metadata"]["labels"]["app"] == "delivery-workload"
        {
            continue;
        }
        let name = pod["metadata"]["name"].as_str().ok_or("Native Pod name")?;
        let before = epoch(pod)?;
        let mut measurements = serde_json::Map::new();
        for file in ["cpu.stat", "memory.current", "memory.peak", "io.stat"] {
            let a = state::now()?;
            let text = lab.kube(
                &["exec", name, "--", "cat", &format!("/sys/fs/cgroup/{file}")],
                None,
                30,
            )?;
            measurements.insert(
                file.into(),
                json!({"started_at_ns":a,"ended_at_ns":state::now()?,"value":text}),
            );
        }
        let component = pod["metadata"]["labels"]["component"]
            .as_str()
            .unwrap_or("");
        let dirs: Vec<&str> = match component {
            "server" => vec!["/var/pinot/server/data"],
            "controller" => vec!["/var/pinot/controller/data"],
            "zookeeper" => vec!["/data", "/datalog"],
            _ if pod["metadata"]["labels"]["app"] == "kafka" => vec!["/var/lib/kafka/data"],
            _ => vec![],
        };
        let allocated = if dirs.is_empty() {
            None
        } else {
            let mut args = vec!["exec", name, "--", "du", "-sk"];
            args.extend(dirs);
            Some(lab.kube(&args, None, 30)?)
        };
        let after: Value =
            serde_json::from_str(&lab.kube(&["get", "pod", name, "-o", "json"], None, 30)?)?;
        let after = epoch(&after)?;
        if before != after {
            return Err("Native container restarted while collecting counters".into());
        }
        actors.insert(name.into(),json!({"pod_uid":pod["metadata"]["uid"],"node":pod["spec"]["nodeName"],"resources":pod["spec"]["containers"][0]["resources"],"container_epoch_before":before,"container_epoch_after":after,"measurements":measurements,"allocated_kib":allocated}));
    }
    Ok(json!({"started_at_ns":started,"ended_at_ns":state::now()?,"actors":actors}))
}
fn counters(metric: &str, text: &str) -> Result<BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let f = line.split_whitespace().collect::<Vec<_>>();
        if metric == "cpu.stat" {
            if f.len() != 2 {
                return Err("Malformed native CPU counter".into());
            }
            if out.insert(f[0].into(), f[1].parse()?).is_some() {
                return Err("Duplicate native CPU field".into());
            }
        } else {
            let device = f.first().ok_or("Native device")?;
            let parts = device.split(':').collect::<Vec<_>>();
            if parts.len() != 2 || parts.iter().any(|s| s.parse::<u32>().is_err()) {
                return Err("Invalid native major:minor device".into());
            }
            for v in &f[1..] {
                let (key, value) = v.split_once('=').ok_or("Native device field")?;
                if out
                    .insert(format!("{device}/{key}"), value.parse()?)
                    .is_some()
                {
                    return Err("Duplicate native device field".into());
                }
            }
        }
    }
    Ok(out)
}
pub fn reduce_snapshot(before: &Value, after: &Value) -> Result<Value> {
    let left = before["actors"].as_object().ok_or("Before roles")?;
    let right = after["actors"].as_object().ok_or("After roles")?;
    let names = left.keys().chain(right.keys()).collect::<BTreeSet<_>>();
    let mut roles = serde_json::Map::new();
    for name in names {
        let (Some(a), Some(b)) = (left.get(name), right.get(name)) else {
            roles.insert(
                name.clone(),
                json!({"unavailable":"Role absent from one snapshot"}),
            );
            continue;
        };
        if a["container_epoch_before"] != a["container_epoch_after"]
            || b["container_epoch_before"] != b["container_epoch_after"]
            || a["container_epoch_before"] != b["container_epoch_before"]
            || [
                &a["container_epoch_before"],
                &a["container_epoch_after"],
                &b["container_epoch_before"],
                &b["container_epoch_after"],
            ]
            .iter()
            .any(|value| !valid_epoch(value))
        {
            roles.insert(
                name.clone(),
                json!({"unavailable":"Native container epoch changed/missing"}),
            );
            continue;
        }
        let mut reduced = serde_json::Map::new();
        for metric in ["cpu.stat", "io.stat"] {
            let one = &a["measurements"][metric];
            let two = &b["measurements"][metric];
            let (Some(x), Some(y)) = (one["value"].as_str(), two["value"].as_str()) else {
                reduced.insert(metric.into(), json!({"unavailable":"Counter file missing"}));
                continue;
            };
            let x = counters(metric, x)?;
            let y = counters(metric, y)?;
            if x.is_empty()
                || x.keys().ne(y.keys())
                || !required_fields(metric, &x)
                || !required_fields(metric, &y)
            {
                reduced.insert(
                    metric.into(),
                    json!({"unavailable":"Counter/device/field set changed or empty"}),
                );
                continue;
            }
            let min = two["started_at_ns"]
                .as_u64()
                .ok_or("Counter start")?
                .checked_sub(one["ended_at_ns"].as_u64().ok_or("Counter end")?)
                .ok_or("Counter capture windows overlap/regress")?;
            let max = two["ended_at_ns"]
                .as_u64()
                .ok_or("Counter end")?
                .checked_sub(one["started_at_ns"].as_u64().ok_or("Counter start")?)
                .ok_or("Counter observation time regressed")?;
            if min == 0 {
                return Err("Nonpositive native counter interval".into());
            }
            let mut delta = serde_json::Map::new();
            let mut bounds = serde_json::Map::new();
            let mut valid = true;
            for (key, old) in x {
                if let Some(d) = y[&key].checked_sub(old) {
                    delta.insert(key.clone(), d.into());
                    bounds.insert(key,json!({"min_per_s":d as f64/(max as f64/1e9),"max_per_s":d as f64/(min as f64/1e9)}));
                } else {
                    valid = false;
                }
            }
            reduced.insert(metric.into(),if valid{json!({"counter_deltas":delta,"observation_interval_s":{"min":min as f64/1e9,"max":max as f64/1e9},"rate_bounds":bounds,"scope":"Native per-field/device differences; no sum across stacked devices or invented exact capture timestamp"})}else{json!({"unavailable":"Counter decreased despite same recorded epoch"})});
        }
        roles.insert(name.clone(),json!({"container_epoch":a["container_epoch_before"],"counters":reduced,"allocated_kib":{"before":a["allocated_kib"],"after":b["allocated_kib"]},"effective_resources":b["resources"]}));
    }
    Ok(roles.into())
}
pub struct Recorder {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<()>>>,
}
impl Recorder {
    pub fn start(lab: &Lab, run: &str) -> Result<Self> {
        let path = lab.results.join(format!("native-resources-{run}.jsonl"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let lab = lab.clone();
        let worker = thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) {
                for node in &lab.workers {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let path = format!("/api/v1/nodes/{node}/proxy/stats/summary");
                    let value = lab
                        .kube(&["get", "--raw", &path], None, 10)
                        .and_then(|s| Ok(serde_json::from_str::<Value>(&s)?));
                    let row = match value {
                        Ok(raw) => {
                            json!({"at_ns":state::now()?,"node":node,"pods":raw["pods"].as_array().ok_or("Kubelet pods")?.iter().filter(|p|p["podRef"]["namespace"]==crate::cluster::NAMESPACE).collect::<Vec<_>>()})
                        }
                        Err(e) => json!({"at_ns":state::now()?,"node":node,"error":e.to_string()}),
                    };
                    writeln!(file, "{row}")?;
                    file.flush()?;
                    file.sync_data()?;
                }
                for _ in 0..20 {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Ok(())
        });
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
    pub fn finish(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        self.worker
            .take()
            .ok_or("Resource worker")?
            .join()
            .map_err(|_| "Resource worker panicked")?
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub fn summarize(path: &Path) -> Result<Value> {
    let mut actors = BTreeMap::<String, Value>::new();
    let mut errors = 0u64;
    crate::history::lines(path, |row| {
        if row.get("error").is_some() {
            errors += 1;
        }
        if let Some(pods) = row["pods"].as_array() {
            for pod in pods {
                let uid = pod["podRef"]["uid"].as_str().ok_or("Sample Pod UID")?;
                for container in pod["containers"].as_array().ok_or("Sample containers")? {
                    let name = container["name"].as_str().ok_or("Sample container name")?;
                    let key = format!("{uid}/{name}");
                    let actor=actors.entry(key).or_insert(json!({"pod":pod["podRef"],"container":name,"samples":0,"cpu_pct_one_core":[],"memory_bytes":[],"working_set_bytes":[]}));
                    actor["samples"] = (actor["samples"].as_u64().ok_or("samples")? + 1).into();
                    for (metric, group, field, divisor) in [
                        ("cpu_pct_one_core", "cpu", "usageNanoCores", 10000000.0),
                        ("memory_bytes", "memory", "usageBytes", 1.0),
                        ("working_set_bytes", "memory", "workingSetBytes", 1.0),
                    ] {
                        if let Some(n) = container[group][field].as_u64() {
                            actor[metric]
                                .as_array_mut()
                                .ok_or("samples")?
                                .push(json!(n as f64 / divisor));
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut summaries = Vec::new();
    for mut actor in actors.into_values() {
        for metric in ["cpu_pct_one_core", "memory_bytes", "working_set_bytes"] {
            let values = actor[metric]
                .as_array()
                .ok_or("Metric samples")?
                .iter()
                .map(|v| v.as_f64().ok_or("Sample number"))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            actor[metric] = if values.is_empty() {
                json!({"unavailable":"Native samples missing"})
            } else {
                json!({"samples":values.len(),"min":values.iter().copied().fold(f64::INFINITY,f64::min),"max":values.iter().copied().fold(f64::NEG_INFINITY,f64::max),"mean":values.iter().sum::<f64>()/values.len()as f64})
            };
        }
        summaries.push(actor);
    }
    Ok(
        json!({"actors":summaries,"collector_errors":errors,"scope":"Native kubelet interval gauges; no synchronized stack peak or inferred lifetime/network counter delta. Counter epochs/device identities are separately bracketed in native snapshots."}),
    )
}

fn required_fields(metric: &str, values: &BTreeMap<String, u64>) -> bool {
    if metric == "cpu.stat" {
        return values.contains_key("usage_usec");
    }
    let devices = values
        .keys()
        .filter_map(|key| key.split_once('/').map(|(device, _)| device))
        .collect::<BTreeSet<_>>();
    !devices.is_empty()
        && devices.iter().all(|device| {
            ["rbytes", "wbytes", "rios", "wios"]
                .iter()
                .all(|field| values.contains_key(&format!("{device}/{field}")))
        })
}
fn valid_epoch(value: &Value) -> bool {
    value.is_object()
        && ["pod_uid", "container_id", "started_at"]
            .iter()
            .all(|name| {
                value[name]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
            })
        && value["restart_count"].as_u64().is_some()
        && value["started_at"]
            .as_str()
            .is_some_and(|text| chrono::DateTime::parse_from_rfc3339(text).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn snapshots() -> (Value, Value) {
        let role = |start: u64, end: u64, cpu: &str, io: &str| json!({"container_epoch_before":{"pod_uid":"original-pod","container_id":"containerd://original","restart_count":0,"started_at":"2026-11-29T10:00:00Z"},"container_epoch_after":{"pod_uid":"original-pod","container_id":"containerd://original","restart_count":0,"started_at":"2026-11-29T10:00:00Z"},"measurements":{"cpu.stat":{"started_at_ns":start,"ended_at_ns":end,"value":cpu},"io.stat":{"started_at_ns":start,"ended_at_ns":end,"value":io}}});
        (
            json!({"actors":{"server":role(1000000000,2000000000,"usage_usec 10","8:0 rbytes=10 wbytes=20 rios=2 wios=3\n253:0 rbytes=10 wbytes=20 rios=2 wios=3")}}),
            json!({"actors":{"server":role(4000000000,5000000000,"usage_usec 30","8:0 rbytes=20 wbytes=50 rios=4 wios=7\n253:0 rbytes=20 wbytes=50 rios=4 wios=7")}}),
        )
    }
    #[test]
    fn equal_empty_partial_and_mistyped_epochs_never_qualify_deltas() -> Result<()> {
        let (before, after) = snapshots();
        for field in [
            "all",
            "pod_uid",
            "container_id",
            "restart_count",
            "started_at",
        ] {
            for mistyped in [false, true] {
                let mut a = before.clone();
                let mut b = after.clone();
                for snapshot in [&mut a, &mut b] {
                    for key in ["container_epoch_before", "container_epoch_after"] {
                        let epoch = &mut snapshot["actors"]["server"][key];
                        if field == "all" {
                            *epoch = json!({});
                        } else if mistyped {
                            epoch[field] = json!(-1);
                        } else {
                            epoch.as_object_mut().ok_or("epoch")?.remove(field);
                        }
                    }
                }
                let value = reduce_snapshot(&a, &b)?;
                assert!(
                    value["server"]["unavailable"].is_string(),
                    "{field} mistyped={mistyped}"
                );
                assert!(value["server"].get("counters").is_none());
            }
        }
        Ok(())
    }
    #[test]
    fn native_io_keeps_devices_and_bounds_real_capture_intervals() -> Result<()> {
        let (a, b) = snapshots();
        let value = reduce_snapshot(&a, &b)?;
        let io = &value["server"]["counters"]["io.stat"];
        assert_eq!(io["counter_deltas"]["8:0/wbytes"], 30);
        assert_eq!(io["counter_deltas"]["253:0/wbytes"], 30);
        assert_eq!(io["rate_bounds"]["8:0/wbytes"]["min_per_s"], 7.5);
        assert_eq!(io["rate_bounds"]["8:0/wbytes"]["max_per_s"], 15.0);
        assert!(io.get("total").is_none());
        Ok(())
    }
    #[test]
    fn epoch_missing_fields_and_counter_resets_never_become_zero_io() -> Result<()> {
        for mode in 0..3 {
            let (a, mut b) = snapshots();
            match mode {
                0 => {
                    b["actors"]["server"]["container_epoch_after"]["pod_uid"] = "replacement".into()
                }
                1 => {
                    b["actors"]["server"]["measurements"]["io.stat"]["value"] =
                        "8:0 wbytes=50".into()
                }
                _ => {
                    b["actors"]["server"]["measurements"]["io.stat"]["value"] =
                        "8:0 rbytes=1 wbytes=1 rios=1 wios=1\n253:0 rbytes=1 wbytes=1 rios=1 wios=1"
                            .into()
                }
            };
            let result = reduce_snapshot(&a, &b)?;
            assert!(
                result["server"]["unavailable"].is_string()
                    || result["server"]["counters"]["io.stat"]["unavailable"].is_string()
            );
        }
        Ok(())
    }
}
