//! Bracket native counters with immutable container ID + process epoch. Samples
//! from a changing epoch remain evidence but cannot produce counter deltas.
use crate::{Result, deployment::Lab, state};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub struct Recorder {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<()>>>,
}
impl Recorder {
    pub fn start(lab: &Lab, label: &str) -> Result<Self> {
        let path = lab
            .results
            .join(format!("native-resource-{}.jsonl", state::now()?));
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let info = lab.api("/info")?;
        writeln!(
            file,
            "{}",
            json!({"type":"environment","at_ns":state::now()?,"label":label,"project":lab.project,"generation":lab.owner(false)?["generation"],"environment":info,"cotenancy":lab.names("container",false)?,"scope":"Native role samples including workload actors; sample-time resource diagnostics, not a capacity ranking or host-controller CPU measurement"})
        )?;
        file.sync_all()?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let lab = lab.clone();
        let worker = thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) {
                let began = Instant::now();
                let started = state::now()?;
                let mut actors = Vec::new();
                for row in lab.names("container", true)? {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let id = row["ID"].as_str().ok_or("native ID")?;
                    let outcome = (|| -> Result<Value> {
                        let before = lab.inspect("container", id)?;
                        if before["State"]["Running"] != true {
                            return Ok(
                                json!({"id":id,"unavailable":"Stopped before sample","running":false}),
                            );
                        }
                        let stats = lab.api(&format!(
                            "/containers/{id}/stats?stream=false&one-shot=true"
                        ))?;
                        let after = lab.inspect("container", id)?;
                        let epoch = before["Id"] == after["Id"]
                            && before["State"]["StartedAt"] == after["State"]["StartedAt"]
                            && after["State"]["Running"] == true;
                        Ok(
                            json!({"id":id,"name":before["Name"],"epoch_before":before["State"]["StartedAt"],"epoch_after":after["State"]["StartedAt"],"epoch_valid":epoch,"image_id":before["Image"],"limits":{"memory_bytes":before["HostConfig"]["Memory"],"nano_cpus":before["HostConfig"]["NanoCpus"]},"counters":stats}),
                        )
                    })();
                    actors.push(
                        outcome.unwrap_or_else(|e| json!({"id":id,"unavailable":e.to_string()})),
                    );
                }
                let mut disk = serde_json::Map::new();
                for role in &crate::deployment::ROLES[1..] {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let v = lab.compose(&["exec", "-T", role, "du", "-sk", "/data"], 15);
                    disk.insert(
                        (*role).into(),
                        match v {
                            Ok(text) => text
                                .split_whitespace()
                                .next()
                                .and_then(|x| x.parse::<u64>().ok())
                                .and_then(|n| n.checked_mul(1024))
                                .map_or_else(
                                    || json!({"unavailable":"Malformed du"}),
                                    |n| json!(n),
                                ),
                            Err(e) => json!({"unavailable":e.to_string()}),
                        },
                    );
                }
                writeln!(
                    file,
                    "{}",
                    json!({"type":"resources","started_at_ns":started,"ended_at_ns":state::now()?,"phase":fs::read_to_string(lab.results.join("native-phase")).unwrap_or_else(|_|"unknown".into()),"actors":actors,"allocated_data_directory_bytes_including_logs_and_metadata":disk})
                )?;
                file.flush()?;
                file.sync_data()?;
                while began.elapsed() < Duration::from_secs(2) && !cancel.load(Ordering::Relaxed) {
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
            .ok_or("Missing recorder worker")?
            .join()
            .map_err(|_| "Resource collector panicked")?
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
pub fn cgroups(lab: &Lab) -> Result<Value> {
    let owner = lab.owner(false)?;
    let mut values = serde_json::Map::new();
    for role in &crate::deployment::ROLES[1..] {
        let id = owner["inventory"]["containers"][*role]["Id"]
            .as_str()
            .ok_or("native role ID")?;
        let before = lab.inspect("container", id)?;
        if before["State"]["Running"] != true {
            return Err("Required role stopped before counter capture".into());
        }
        let text = lab.compose(&["exec", "-T", role, "cat", "/sys/fs/cgroup/io.stat"], 30)?;
        let after = lab.inspect("container", id)?;
        if before["Id"] != id
            || after["Id"] != id
            || before["State"]["StartedAt"]
                .as_str()
                .is_none_or(str::is_empty)
            || before["State"]["StartedAt"] != after["State"]["StartedAt"]
            || after["State"]["Running"] != true
        {
            return Err("Process epoch changed during I/O capture".into());
        }
        let epoch = json!({"container_id":id,"started_at":before["State"]["StartedAt"]});
        values.insert((*role).into(),json!({"container_id":id,"started_at":before["State"]["StartedAt"],"observed_at_ns":state::now()?,"io_stat":text,"epoch_bracketed":true,"counter_epoch_before":epoch,"counter_epoch_after":epoch}));
    }
    Ok(values.into())
}

fn device_counters(text: &str) -> Result<BTreeMap<String, BTreeMap<String, u64>>> {
    let mut devices = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let device = fields.next().ok_or("Missing I/O device")?;
        let parts: Vec<_> = device.split(':').collect();
        if parts.len() != 2
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
            || devices.contains_key(device)
        {
            return Err("Invalid/duplicate I/O device identity".into());
        }
        let mut values = BTreeMap::new();
        for field in fields {
            let (key, value) = field.split_once('=').ok_or("Invalid I/O counter field")?;
            if key.is_empty()
                || values.contains_key(key)
                || value.is_empty()
                || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return Err("Invalid/duplicate I/O counter field".into());
            }
            values.insert(key.to_owned(), value.parse()?);
        }
        devices.insert(device.to_owned(), values);
    }
    Ok(devices)
}

/// Current native captures use bracketed immutable process identities and keep
/// each kernel device distinct. Historical aggregate arithmetic lives in report.
pub(crate) fn native_io(value: &Value) -> Result<Value> {
    let before = value["before"]
        .as_object()
        .ok_or("Missing native I/O before snapshot")?;
    let after = value["after"]
        .as_object()
        .ok_or("Missing native I/O after snapshot")?;
    if before.is_empty() && after.is_empty() {
        return Err("Native I/O capture has no role observations".into());
    }
    let roles: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut output = serde_json::Map::new();
    for role in roles {
        let a = before.get(role).unwrap_or(&Value::Null);
        let b = after.get(role).unwrap_or(&Value::Null);
        let epoch = |record: &Value| -> bool {
            record["epoch_bracketed"] == true
                && ["container_id", "started_at"]
                    .iter()
                    .all(|key| record[*key].as_str().is_some_and(|v| !v.is_empty()))
                && record["counter_epoch_before"]
                    == json!({"container_id":record["container_id"],"started_at":record["started_at"]})
                && record["counter_epoch_after"] == record["counter_epoch_before"]
        };
        let mut result = json!({"counter_epoch_verified":false,"raw_counters":{"before":a["io_stat"],"after":b["io_stat"]},"scope":"Per-device cgroup counters; stacked major:minor devices are not summed. Missing, changed or reset intervals are unavailable, never zero."});
        let reason = if !epoch(a)
            || !epoch(b)
            || a["container_id"] != b["container_id"]
            || a["started_at"] != b["started_at"]
        {
            Some("Immutable process epoch missing, changed or not bracketed during capture")
        } else {
            None
        };
        if let Some(reason) = reason {
            result["unavailable"] = json!(reason);
            output.insert(role.clone(), result);
            continue;
        }
        result["counter_epoch_verified"] = json!(true);
        let seconds = match (a["observed_at_ns"].as_u64(), b["observed_at_ns"].as_u64()) {
            (Some(a), Some(b)) if b > a => (b - a) as f64 / 1e9,
            _ => {
                result["unavailable"] = json!("Missing or nonpositive observation interval");
                output.insert(role.clone(), result);
                continue;
            }
        };
        result["observed_s"] = json!(seconds);
        let texts = [a["io_stat"].as_str(), b["io_stat"].as_str()];
        if texts.iter().any(|s| s.is_none_or(|s| s.trim().is_empty())) {
            result["unavailable"] = json!("I/O counters missing or empty");
            output.insert(role.clone(), result);
            continue;
        }
        let a = device_counters(texts[0].unwrap())?;
        let b = device_counters(texts[1].unwrap())?;
        if !a.keys().eq(b.keys())
            || a.iter().any(|(device, fields)| {
                !fields.keys().eq(b[device].keys())
                    || ["rbytes", "wbytes", "rios", "wios"]
                        .iter()
                        .any(|key| !fields.contains_key(*key))
            })
        {
            result["unavailable"] =
                json!("I/O device identities or counter fields changed/incomplete");
            output.insert(role.clone(), result);
            continue;
        }
        let mut deltas = serde_json::Map::new();
        let mut rates = serde_json::Map::new();
        let mut reset = false;
        for (device, fields) in a {
            let mut delta = serde_json::Map::new();
            let mut rate = serde_json::Map::new();
            for (key, old) in fields {
                if let Some(n) = b[&device][&key].checked_sub(old) {
                    delta.insert(key.clone(), json!(n));
                    rate.insert(key, json!(n as f64 / seconds));
                } else {
                    reset = true;
                }
            }
            deltas.insert(device.clone(), Value::Object(delta));
            rates.insert(device, Value::Object(rate));
        }
        if reset {
            result["unavailable"] = json!("I/O counters decreased within the recorded epoch");
        } else {
            result["counter_deltas"] = Value::Object(deltas);
            result["per_second"] = Value::Object(rates);
        }
        output.insert(role.clone(), result);
    }
    Ok(output.into())
}

/// Reduce only intervals bounded by the same native process epoch. A skipped
/// interval is never filled with a post-restart lifetime counter or a zero.
pub fn summarize(path: &std::path::Path) -> Result<Value> {
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Actor {
        samples: u64,
        memory_samples: u64,
        memory_sum: u128,
        memory_peak: u64,
        previous: Option<(String, i64, BTreeMap<String, u64>)>,
        deltas: BTreeMap<String, u128>,
        windows: BTreeMap<String, f64>,
        cpu_seconds: f64,
        cpu_window: f64,
        util_min: Option<f64>,
        util_max: Option<f64>,
        gaps: u64,
        unavailable: BTreeMap<String, u64>,
        identity: Value,
    }
    let mut actors: BTreeMap<String, Actor> = BTreeMap::new();
    let mut disk: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    let mut environment = Value::Null;
    let mut peak_sum: Option<u128> = None;
    let mut known_memory_peak: Option<u128> = None;
    let mut complete_memory_samples = 0u64;
    let mut incomplete_memory_samples = 0u64;
    for sample in crate::history::rows(path, false)? {
        if sample["type"] == "environment" {
            environment = sample;
            continue;
        }
        let mut sum = 0u128;
        let mut memory_observed = false;
        let mut memory_complete = true;
        let mut seen = BTreeSet::new();
        for item in sample["actors"].as_array().ok_or("Resource actors")? {
            let id = item["id"].as_str().ok_or("Actor ID")?.to_owned();
            if !seen.insert(id.clone()) {
                return Err("Duplicate actor in resource sample".into());
            }
            let a = actors.entry(id.clone()).or_default();
            a.samples += 1;
            a.identity = json!({"id":id,"name":item["name"],"image_id":item["image_id"],"limits":item["limits"]});
            let raw = &item["counters"];
            if let Some(memory) = raw["memory_stats"]["usage"].as_u64() {
                a.memory_samples += 1;
                a.memory_sum += u128::from(memory);
                a.memory_peak = a.memory_peak.max(memory);
                sum += u128::from(memory);
                memory_observed = true;
            } else if item["running"] != false {
                memory_complete = false;
                *a.unavailable.entry("memory_bytes".into()).or_default() += 1;
            }
            if item["epoch_valid"] != true
                || item["epoch_before"].as_str().is_none_or(str::is_empty)
                || item["epoch_after"] != item["epoch_before"]
            {
                a.previous = None;
                a.gaps += 1;
                continue;
            }
            let epoch = format!(
                "{id}:{}",
                item["epoch_before"].as_str().ok_or("Process epoch")?
            );
            let Some(timestamp) = raw["read"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .and_then(|t| t.timestamp_nanos_opt())
            else {
                a.previous = None;
                a.gaps += 1;
                continue;
            };
            let mut counters = BTreeMap::new();
            if let Some(cpu) = raw["cpu_stats"]["cpu_usage"]["total_usage"].as_u64() {
                counters.insert("cpu_ns".into(), cpu);
            } else {
                *a.unavailable.entry("cpu_ns".into()).or_default() += 1;
            }
            if let Some(networks) = raw["networks"].as_object() {
                if networks.is_empty() {
                    *a.unavailable
                        .entry("network_interfaces".into())
                        .or_default() += 1;
                }
                for (interface, v) in networks {
                    for direction in ["rx_bytes", "tx_bytes"] {
                        let key = format!("network_{interface}_{direction}");
                        if let Some(n) = v[direction].as_u64() {
                            counters.insert(key, n);
                        } else {
                            *a.unavailable.entry(key).or_default() += 1;
                        }
                    }
                }
            } else {
                *a.unavailable
                    .entry("network_interfaces".into())
                    .or_default() += 1;
            }
            for (native, suffix) in [
                ("io_service_bytes_recursive", "bytes"),
                ("io_serviced_recursive", "ios"),
            ] {
                if let Some(values) = raw["blkio_stats"][native].as_array() {
                    if values.is_empty() {
                        *a.unavailable.entry(format!("disk_{suffix}")).or_default() += 1;
                    }
                    let mut devices = BTreeMap::<String, BTreeMap<String, u64>>::new();
                    for v in values {
                        let op = v["op"]
                            .as_str()
                            .ok_or("Native I/O direction")?
                            .to_ascii_lowercase();
                        if op != "read" && op != "write" {
                            continue;
                        }
                        let major = v["major"]
                            .as_u64()
                            .ok_or("Missing I/O major device identity")?;
                        let minor = v["minor"]
                            .as_u64()
                            .ok_or("Missing I/O minor device identity")?;
                        let device = format!("{major}:{minor}");
                        let n = v["value"].as_u64().ok_or("Native I/O counter")?;
                        if devices.entry(device).or_default().insert(op, n).is_some() {
                            return Err("Duplicate per-device I/O direction".into());
                        }
                    }
                    for (device, fields) in devices {
                        if ["read", "write"].iter().any(|op| !fields.contains_key(*op)) {
                            *a.unavailable
                                .entry(format!("disk_{device}_{suffix}"))
                                .or_default() += 1;
                            continue;
                        }
                        for (op, n) in fields {
                            counters.insert(format!("disk_{device}_{op}_{suffix}"), n);
                        }
                    }
                } else {
                    *a.unavailable.entry(format!("disk_{suffix}")).or_default() += 1;
                }
            }
            if let Some((previous_epoch, previous_time, previous)) = &a.previous {
                if previous_epoch == &epoch
                    && timestamp > *previous_time
                    && previous.keys().eq(counters.keys())
                {
                    let seconds = (timestamp - *previous_time) as f64 / 1e9;
                    for (key, now) in &counters {
                        if let Some(old) = previous.get(key) {
                            if let Some(delta) = now.checked_sub(*old) {
                                *a.deltas.entry(key.clone()).or_default() += u128::from(delta);
                                *a.windows.entry(key.clone()).or_default() += seconds;
                                if key == "cpu_ns" {
                                    let cpu = delta as f64 / 1e9;
                                    a.cpu_seconds += cpu;
                                    a.cpu_window += seconds;
                                    let util = 100.0 * cpu / seconds;
                                    a.util_min = Some(a.util_min.map_or(util, |v| v.min(util)));
                                    a.util_max = Some(a.util_max.map_or(util, |v| v.max(util)));
                                }
                            } else {
                                a.gaps += 1;
                            }
                        }
                    }
                } else {
                    a.gaps += 1;
                }
            }
            a.previous = Some((epoch, timestamp, counters));
        }
        for (id, actor) in &mut actors {
            if !seen.contains(id) && actor.previous.take().is_some() {
                actor.gaps += 1;
            }
        }
        if memory_observed {
            known_memory_peak = Some(known_memory_peak.map_or(sum, |v| v.max(sum)));
            if memory_complete {
                complete_memory_samples += 1;
                peak_sum = Some(peak_sum.map_or(sum, |v| v.max(sum)));
            }
        }
        if !memory_complete {
            incomplete_memory_samples += 1;
        }
        if let Some(values) =
            sample["allocated_data_directory_bytes_including_logs_and_metadata"].as_object()
        {
            for (role, v) in values {
                if let Some(n) = v.as_u64() {
                    let p = disk.entry(role.clone()).or_insert((n, n, n));
                    p.0 = p.0.min(n);
                    p.1 = p.1.max(n);
                    p.2 = n;
                }
            }
        }
    }
    let actors=actors.into_values().map(|a|json!({"identity":a.identity,"samples":a.samples,"memory_samples":a.memory_samples,"sampled_mean_memory_bytes":if a.memory_samples>0{Some(a.memory_sum as f64/a.memory_samples as f64)}else{None},"peak_memory_bytes":if a.memory_samples>0{Some(a.memory_peak)}else{None},"observed_cpu_core_seconds":if a.cpu_window>0.0{Some(a.cpu_seconds)}else{None},"observed_cpu_seconds":a.cpu_window,"cpu_utilization_pct_one_core_average":if a.cpu_window>0.0{Some(100.0*a.cpu_seconds/a.cpu_window)}else{None},"cpu_utilization_pct_one_core_min":a.util_min,"cpu_utilization_pct_one_core_max":a.util_max,"counter_deltas":a.deltas,"counter_observed_seconds":a.windows,"counter_per_second":a.deltas.iter().map(|(k,v)|(k.clone(),json!(*v as f64/a.windows[k]))).collect::<serde_json::Map<_,_>>(),"unavailable_field_samples":a.unavailable,"unavailable_or_discontinuous_intervals":a.gaps})).collect::<Vec<_>>();
    let disk = disk
        .into_iter()
        .map(|(k, (min, max, last))| (k, json!({"min":min,"max":max,"last":last})))
        .collect::<serde_json::Map<_, _>>();
    Ok(
        json!({"environment":environment,"actors":actors,"sampled_aggregate_memory_peak_bytes":peak_sum,"complete_memory_samples":complete_memory_samples,"incomplete_memory_samples":incomplete_memory_samples,"sampled_known_actor_memory_peak_bytes":known_memory_peak,"allocated_data_directory_bytes_including_logs_and_metadata":disk,"limits":["Only same-ID, bracketed same-StartedAt, positive-time intervals with identical available counter fields contribute; absent actors, changed field/device sets and missing/reset counters create gaps, never zeros.","Disk counters retain each major:minor device and network counters each interface. Stacked devices are not summed into physical traffic.","Per-role snapshots are serial and aggregate memory is sampled, not simultaneous or a native stack high-water mark.","Raw Docker disk bytes/IOPS are not physical device latency or queue depth; short-lived actors can escape samples.","Host controller resources and gzip CPU cost remain unmeasured; this is not a new comparative benchmark."]}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_memory_is_not_a_zero_or_a_complete_stack_peak() -> Result<()> {
        let root = state::test_directory("missing-memory")?;
        let path = root.join("samples.jsonl");
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"resources","actors":[{"id":"known","counters":{"memory_stats":{"usage":42}}},{"id":"missing"}]})
            ),
        )?;
        let reduced = summarize(&path)?;
        assert_eq!(reduced["sampled_aggregate_memory_peak_bytes"], Value::Null);
        assert_eq!(reduced["sampled_known_actor_memory_peak_bytes"], 42);
        assert_eq!(reduced["incomplete_memory_samples"], 1);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    fn io_snapshot(time: u64, counters: &str) -> Value {
        let epoch = json!({"container_id":"immutable-id","started_at":"first"});
        json!({"container_id":"immutable-id","started_at":"first","epoch_bracketed":true,"counter_epoch_before":epoch,"counter_epoch_after":epoch,"observed_at_ns":time,"io_stat":counters})
    }
    #[test]
    fn native_io_keeps_stacked_devices_and_rejects_changed_or_missing_fields() -> Result<()> {
        let old =
            "254:0 rbytes=0 wbytes=100 rios=0 wios=1\n8:0 rbytes=0 wbytes=100 rios=0 wios=1\n";
        let new =
            "254:0 rbytes=0 wbytes=300 rios=0 wios=3\n8:0 rbytes=0 wbytes=300 rios=0 wios=3\n";
        let mut evidence = json!({"before":{"dn":io_snapshot(1_000_000_000,old)},"after":{"dn":io_snapshot(3_000_000_000,new)}});
        let reduced = native_io(&evidence)?;
        assert_eq!(
            reduced["dn"]["counter_deltas"].as_object().unwrap().len(),
            2
        );
        assert_eq!(reduced["dn"]["counter_deltas"]["254:0"]["wbytes"], 200);
        assert_eq!(reduced["dn"]["per_second"]["8:0"]["wbytes"], 100.0);
        assert!(reduced["dn"]["counter_deltas"].get("wbytes").is_none());
        for text in [
            "",
            "254:0 rbytes=0 wbytes=300 rios=0 wios=3\n",
            "254:0 rbytes=0 wbytes=300 rios=0\n8:0 rbytes=0 wbytes=300 rios=0 wios=3\n",
        ] {
            evidence["after"]["dn"]["io_stat"] = json!(text);
            let reduced = native_io(&evidence)?;
            assert!(reduced["dn"].get("unavailable").is_some());
            assert!(reduced["dn"].get("counter_deltas").is_none());
        }
        Ok(())
    }
    #[test]
    fn native_io_needs_bracketed_immutable_epochs_even_for_positive_deltas() -> Result<()> {
        let mut evidence = json!({"before":{"dn":io_snapshot(1_000_000_000,"8:0 rbytes=0 wbytes=100 rios=0 wios=1")},"after":{"dn":io_snapshot(3_000_000_000,"8:0 rbytes=0 wbytes=300 rios=0 wios=3")}});
        for field in ["container_id", "started_at"] {
            let mut wrong = evidence.clone();
            wrong["after"]["dn"][field] = json!("changed");
            assert_eq!(native_io(&wrong)?["dn"]["counter_epoch_verified"], false);
        }
        evidence["after"]["dn"]["counter_epoch_after"]["started_at"] = json!("restarted");
        assert_eq!(native_io(&evidence)?["dn"]["counter_epoch_verified"], false);
        Ok(())
    }
    #[test]
    fn sampled_io_keeps_device_identity_and_missing_sets_create_gaps() -> Result<()> {
        let root = state::test_directory("resource-devices")?;
        let path = root.join("samples.jsonl");
        let mut file = fs::File::create(&path)?;
        for second in 0..4 {
            let mut devices = vec![];
            for major in if second == 2 { vec![254] } else { vec![254, 8] } {
                for op in ["read", "write"] {
                    devices.push(json!({"major":major,"minor":0,"op":op,"value":100+second*10}));
                }
            }
            writeln!(
                file,
                "{}",
                json!({"type":"resources","actors":[{"id":"id","epoch_valid":true,"epoch_before":"first","epoch_after":"first","counters":{"read":format!("2026-11-29T00:00:0{second}Z"),"cpu_stats":{"cpu_usage":{"total_usage":100+second}},"blkio_stats":{"io_service_bytes_recursive":devices}}}]})
            )?;
        }
        file.sync_all()?;
        let report = summarize(&path)?;
        let actor = &report["actors"][0];
        assert_eq!(actor["counter_deltas"]["disk_254:0_write_bytes"], 10);
        assert_eq!(actor["counter_deltas"]["disk_8:0_write_bytes"], 10);
        assert!(actor["counter_deltas"].get("disk_write_bytes").is_none());
        assert_eq!(actor["unavailable_or_discontinuous_intervals"], 2);
        assert_eq!(actor["unavailable_field_samples"]["disk_ios"], 4);
        assert_eq!(
            actor["counter_observed_seconds"]["disk_254:0_write_bytes"],
            1.0
        );
        Ok(())
    }
    #[test]
    fn positive_post_restart_counter_does_not_cross_epochs() -> Result<()> {
        let root = state::test_directory("resource-epoch")?;
        let path = root.join("samples.jsonl");
        let mut f = fs::File::create(&path)?;
        for (epoch, time, cpu) in [
            ("first", "2026-11-29T00:00:00Z", 100_000_000u64),
            ("second", "2026-11-29T00:00:01Z", 300_000_000),
            ("second", "2026-11-29T00:00:02Z", 350_000_000),
        ] {
            writeln!(
                f,
                "{}",
                json!({"type":"resources","actors":[{"id":"id","epoch_valid":true,"epoch_before":epoch,"epoch_after":epoch,"counters":{"read":time,"cpu_stats":{"cpu_usage":{"total_usage":cpu}},"memory_stats":{"usage":42}}}]})
            )?;
        }
        f.sync_all()?;
        let result = summarize(&path)?;
        assert_eq!(result["actors"][0]["observed_cpu_core_seconds"], 0.05);
        assert_eq!(
            result["actors"][0]["unavailable_or_discontinuous_intervals"],
            1
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
