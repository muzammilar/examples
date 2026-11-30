//! Historical reduction is intentionally separate from native migration runs.
//! Only explicit report/replay commands stream the retained source journals.
use crate::{Result, state};
use chrono::DateTime;
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

fn load(path: &Path) -> Result<Value> {
    state::read_json(path)
}
fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .ok_or_else(|| "Expected evidence string".into())
}
fn number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| "Expected nonnegative evidence integer".into())
}
fn array(value: &Value) -> Result<&Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| "Expected evidence array".into())
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    state::real_tree(path, false)?;
    let mut paths = fs::read_dir(path)?
        .map(|p| p.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}
fn matching(path: &Path, prefix: &str, suffix: &str) -> Result<Vec<PathBuf>> {
    Ok(entries(path)?
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .collect())
}
fn read_rows(path: &Path) -> Result<Vec<Value>> {
    state::regular(path)?;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut line = String::new();
    let mut result = vec![];
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if !line.ends_with('\n') {
            return Err(format!("Truncated stopped journal: {}", path.display()).into());
        }
        result.push(serde_json::from_str(&line)?);
    }
    Ok(result)
}
pub(crate) fn reader_summary(path: &Path) -> Result<Value> {
    let reads = if path.exists() {
        read_rows(path)?
    } else {
        vec![]
    };
    let mut legacy = vec![];
    let mut paged = vec![];
    let mut broker_requests = 0u64;
    for row in &reads {
        if row.get("readback_method").is_none() {
            legacy.push(row);
        } else {
            if row["readback_method"] != "primary-key-range-sweep" {
                return Err("Unknown live readback method".into());
            }
            let requests = number(&row["broker_requests"])?;
            let pages = number(&row["readback_pages"])?;
            if pages > requests || row["result"] == "ok" && (requests == 0 || pages != requests) {
                return Err("Invalid live readback request/page counts".into());
            }
            broker_requests = broker_requests
                .checked_add(requests)
                .ok_or("Readback request count overflow")?;
            paged.push(row);
        }
    }
    let fail = |rows: &[&Value]| rows.iter().filter(|row| row["result"] == "fail").count();
    let max_lag = |rows: &[&Value]| {
        rows.iter()
            .filter_map(|row| row["lagging_entities"].as_u64())
            .max()
            .unwrap_or(0)
    };
    let old = json!({"queries":legacy.len(),"fail":fail(&legacy),"max_lagging_entities":max_lag(&legacy)});
    if paged.is_empty() {
        return Ok(old);
    }
    let mut methods = json!({"primary-key-range-sweep": {
        "sweeps":paged.len(),"broker_requests":broker_requests,"fail":fail(&paged),"max_lagging_entities":max_lag(&paged)
    }});
    if !legacy.is_empty() {
        methods["historical-single-query"] = old;
        methods["historical-single-query"]["broker_requests"] = json!(legacy.len());
    }
    Ok(json!({"by_readback_method":methods}))
}
fn cases(results: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut roots = vec![results.join("cases")];
    roots.extend(
        entries(&results.join("retired"))?
            .iter()
            .map(|p| p.join("cases")),
    );
    let mut found = BTreeMap::new();
    let mut resolved = BTreeSet::new();
    for root in roots {
        for case in entries(&root)? {
            if !case.join("fixture.json").exists() {
                continue;
            }
            state::real_tree(&case, false)?;
            let name = case
                .file_name()
                .ok_or("Missing case name")?
                .to_str()
                .ok_or("Non-UTF8 case name")?
                .to_owned();
            if found.contains_key(&name) || !resolved.insert(fs::canonicalize(&case)?) {
                return Err("Duplicate source case identity/path".into());
            }
            found.insert(name, case);
        }
    }
    Ok(found)
}

// Struct order matches Go Event and Python's insertion-preserving json.dumps.
// Reordering keys changes both encoded bytes and the historical gzip reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    outcome: String,
    at_ns: u64,
    elapsed_ns: u64,
    events: Option<Vec<Event>>,
    error: Option<String>,
}
#[derive(Default)]
struct CountingWriter(u64);
impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn validate_event(event: &Event, fixture: &Value) -> Result<usize> {
    let id = event.order_id;
    if id >= number(&fixture["rows"])? {
        return Err("Event identity outside fixture".into());
    }
    let (slot, status) = match event.version {
        1 => (0, "created"),
        2 => (1, "shipping"),
        3 => (2, "delivered"),
        _ => return Err("Unknown event version".into()),
    };
    let body = if id.is_multiple_of(2) {
        "delivery-event-".repeat(18)
    } else {
        format!(
            "{:x}",
            Sha256::digest(format!("seed=20261128;order={id}").as_bytes())
        )
        .repeat(4)
    };
    if event.customer_id != id % 10000
        || event.cents != 1000 + id * 7
        || event.status != status
        || event.body != body
        || event.time_ms != number(&fixture["time_ms"])? + u64::from(event.version)
    {
        return Err("Event differs from independent deterministic body oracle".into());
    }
    Ok(slot)
}
fn stream_journal(path: &Path, fixture: &Value, outage: Option<(u64, u64)>) -> Result<Value> {
    state::regular(path)?;
    let count = usize::try_from(number(&fixture["rows"])?)?;
    if count == 0 || count > 1_000_000 {
        return Err("Fixture rows outside workload bounds".into());
    }
    let mut invoked = vec![[0u8; 3]; count];
    let mut acknowledged = vec![[0u8; 3]; count];
    let mut compressor = GzEncoder::new(CountingWriter::default(), Compression::new(6));
    let mut total = 0u64;
    let mut bytes = 0u64;
    let mut outage_events = 0u64;
    let mut outage_batches = 0u64;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if !line.ends_with('\n') {
            return Err("Truncated stopped producer journal".into());
        }
        let record: Record = serde_json::from_str(&line)?;
        let _measurement = (record.elapsed_ns, record.error);
        if record.outcome != "invoked" && record.outcome != "ack" {
            return Err("Ambiguous/unknown producer outcome blocks complete qualification".into());
        }
        let events = record.events.ok_or("Mutation record has no events")?;
        if events.is_empty() {
            return Err("Empty mutation record".into());
        }
        let during = outage.is_some_and(|(start, end)| record.at_ns >= start && record.at_ns < end);
        if record.outcome == "ack" && during {
            outage_batches += 1;
        }
        for event in events {
            let slot = validate_event(&event, fixture)?;
            let id = event.order_id as usize;
            let limit = if slot == 2 { 2 } else { 1 };
            if record.outcome == "invoked" {
                invoked[id][slot] += 1;
                if invoked[id][slot] > limit {
                    return Err(
                        "Duplicate invoked event beyond declared version multiplicity".into(),
                    );
                }
            } else {
                acknowledged[id][slot] += 1;
                if acknowledged[id][slot] > invoked[id][slot] {
                    return Err("ACK lacks preceding unique source intent".into());
                }
                let body = serde_json::to_vec(&event)?;
                bytes += body.len() as u64 + 1;
                compressor.write_all(&body)?;
                compressor.write_all(b"\n")?;
                total += 1;
                if during {
                    outage_events += 1;
                }
            }
        }
    }
    if invoked.iter().any(|v| *v != [1, 1, 2]) || acknowledged.iter().any(|v| *v != [1, 1, 2]) {
        return Err("Missing invoked or acknowledged event/version".into());
    }
    let compressed = compressor.finish()?.0;
    Ok(
        json!({"acknowledged_events":total,"event_jsonl_bytes":bytes,"gzip6_bytes":compressed,"outage_acknowledged_events":outage_events,"outage_acknowledged_batches":outage_batches}),
    )
}

fn counter_values(text: &str) -> Result<BTreeMap<String, i64>> {
    let mut values = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 2 && !fields[1].contains('=') {
            *values.entry(fields[0].to_owned()).or_default() += fields[1].parse::<i64>()?;
        } else {
            for field in &fields[1..] {
                let (key, value) = field
                    .split_once('=')
                    .ok_or("Malformed historical counter")?;
                *values.entry(format!("{}/{key}", fields[0])).or_default() +=
                    value.parse::<i64>()?;
            }
        }
    }
    Ok(values)
}
fn historical_deltas(before: &Value, after: &Value) -> Result<Value> {
    let start = number(&before["at_ns"])?;
    let end = number(&after["at_ns"])?;
    let seconds = end
        .checked_sub(start)
        .ok_or("Historical resource clock decreased")? as f64
        / 1e9;
    if seconds <= 0.0 {
        return Err("Nonpositive historical resource interval".into());
    }
    let mut output = Map::new();
    for (actor, b) in after["actors"]
        .as_object()
        .ok_or("Missing historical actors")?
    {
        let a = &before["actors"][actor];
        if a.is_null()
            || a["container_epoch"]
                .as_object()
                .is_none_or(|m| m.is_empty())
            || a["container_epoch"] != b["container_epoch"]
        {
            output.insert(actor.clone(),json!({"unavailable":"Container epoch changed or was not captured; counters cannot be differenced"}));
            continue;
        }
        let mut result = json!({"observed_s":seconds,"container_epoch":b["container_epoch"]});
        for metric in ["cpu.stat", "io.stat"] {
            let a = counter_values(text(&a[metric])?)?;
            let b = counter_values(text(&b[metric])?)?;
            let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
            let mut delta = Map::new();
            for key in keys {
                let n = b.get(key).unwrap_or(&0) - a.get(key).unwrap_or(&0);
                if n < 0 {
                    return Err("Historical counters reset inside observation".into());
                }
                delta.insert(key.clone(), json!(n));
            }
            result[metric] = if delta.is_empty() {
                json!({"unavailable":"No device counters exposed"})
            } else {
                Value::Object(delta)
            };
        }
        if let Some(usage) = result["cpu.stat"]["usage_usec"].as_u64() {
            let cpu = usage as f64 / 1e6;
            result["cpu_core_s"] = json!(cpu);
            result["mean_cpu_pct_one_core"] = json!(cpu / seconds * 100.0);
        }
        if result["io.stat"].get("unavailable").is_none() {
            result["io_per_s_by_device"] = Value::Object(
                result["io.stat"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), json!(number(v)? as f64 / seconds))))
                    .collect::<Result<_>>()?,
            );
        }
        output.insert(actor.clone(), result);
    }
    Ok(output.into())
}

#[derive(Default)]
struct Samples {
    name: String,
    container: String,
    values: BTreeMap<String, Vec<f64>>,
}
struct Network {
    name: String,
    first: Value,
    last: Value,
    samples: u64,
    reset: bool,
}
fn summary(values: &[f64]) -> Value {
    // Python divides every native sample (including memory / 1) before
    // statistics.mean: min/max/mean remain floats, sample counts integers.
    // Preserve those types here instead of normalizing counts in comparison.
    let mut sum = 0.0f64;
    let mut correction = 0.0;
    for &v in values {
        let next = sum + v;
        correction += if sum.abs() >= v.abs() {
            (sum - next) + v
        } else {
            (v - next) + sum
        };
        sum = next;
    }
    json!({"samples":values.len(),"min":values.iter().copied().fold(f64::INFINITY,f64::min),"max":values.iter().copied().fold(f64::NEG_INFINITY,f64::max),"mean":(sum+correction)/values.len() as f64})
}
fn timestamp_micros(value: &Value) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(text(value)?)?.timestamp_micros())
}
fn sampled(path: &Path) -> Result<Value> {
    let mut actors = Vec::<Samples>::new();
    let mut actor_index = BTreeMap::new();
    let mut networks = Vec::<Network>::new();
    let mut network_index = BTreeMap::new();
    let mut errors = 0u64;
    for row in read_rows(path)? {
        errors += u64::from(row.get("error").is_some());
        for pod in row["pods"].as_array().into_iter().flatten() {
            let uid = text(&pod["podRef"]["uid"])?;
            let name = text(&pod["podRef"]["name"])?;
            if pod["network"]["time"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            {
                let n = &pod["network"];
                let index = *network_index.entry(uid.to_owned()).or_insert_with(|| {
                    networks.push(Network {
                        name: name.into(),
                        first: n.clone(),
                        last: n.clone(),
                        samples: 0,
                        reset: false,
                    });
                    networks.len() - 1
                });
                let observation = &mut networks[index];
                for metric in ["rxBytes", "txBytes"] {
                    if let (Some(now), Some(old)) =
                        (n[metric].as_u64(), observation.last[metric].as_u64())
                    {
                        observation.reset |= now < old;
                    }
                }
                observation.last = n.clone();
                observation.samples += 1;
            }
            for container in array(&pod["containers"])? {
                let container_name = text(&container["name"])?;
                let key = (uid.to_owned(), container_name.to_owned());
                let index = *actor_index.entry(key).or_insert_with(|| {
                    actors.push(Samples {
                        name: name.into(),
                        container: container_name.into(),
                        ..Samples::default()
                    });
                    actors.len() - 1
                });
                for (metric, group, field, divisor) in [
                    ("cpu_pct_one_core", "cpu", "usageNanoCores", 1e7),
                    ("memory_bytes", "memory", "usageBytes", 1.0),
                    ("working_set_bytes", "memory", "workingSetBytes", 1.0),
                ] {
                    if let Some(n) = container[group][field].as_u64() {
                        actors[index]
                            .values
                            .entry(metric.into())
                            .or_default()
                            .push(n as f64 / divisor);
                    }
                }
            }
        }
    }
    let mut network_summary = vec![];
    for n in networks {
        let seconds =
            (timestamp_micros(&n.last["time"])? - timestamp_micros(&n.first["time"])?) as f64 / 1e6;
        let mut result = json!({"name":n.name,"samples":n.samples,"observed_s":seconds,"interface":n.last["name"]});
        if n.reset
            || seconds <= 0.0
            || ["rxBytes", "txBytes"]
                .iter()
                .any(|k| n.first[*k].as_u64().is_none() || n.last[*k].as_u64().is_none())
        {
            result["unavailable"] =
                json!("Counter reset, incomplete fields or no advancing native observation window");
        } else {
            for metric in ["rxBytes", "txBytes"] {
                let delta = number(&n.last[metric])?
                    .checked_sub(number(&n.first[metric])?)
                    .ok_or("Network counter decreased")?;
                result["byte_deltas"][metric] = json!(delta);
                result["bytes_per_s"][metric] = json!(delta as f64 / seconds);
            }
        }
        network_summary.push(result);
    }
    let actors = actors
        .into_iter()
        .map(|actor| {
            let mut v = json!({"name":actor.name,"container":actor.container});
            for (k, values) in actor.values {
                v[&k] = summary(&values);
            }
            v
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"errors":errors,"network":network_summary,"scope":"Native kubelet interval samples; network deltas use each Pod's native sample window. Short-lived actors may be missed; no synchronized aggregate peak is inferred.","actors":actors}),
    )
}

fn verify_case_metadata(case: &Path, trial: &Value) -> Result<(Value, Value, Vec<Value>)> {
    let fixture = load(&case.join("fixture.json"))?;
    let status = load(&case.join("case-status.json"))?;
    let producer = load(&case.join("producer-done.json"))?;
    if status["passed"] != true
        || fixture["run"] != trial["run"]
        || fixture["rows"] != trial["rows"]
        || producer["batch_entities"] != trial["batch_entities"]
        || producer["inter_batch_pause_ms"] != 0
    {
        return Err("Failed or mismatched historical case/producer settings".into());
    }
    let verifications = matching(case, "verify-", ".json")?
        .iter()
        .map(|p| load(p))
        .collect::<Result<Vec<_>>>()?;
    if verifications.is_empty()
        || verifications.iter().any(|v| {
            v["passed"] != true
                || v["entities"] != fixture["rows"]
                || v["stored"] != fixture["rows"]
                || v["missing"].as_u64() != Some(0)
                || v["mismatch"].as_u64() != Some(0)
        })
    {
        return Err("Incomplete or failed native exact-body verification".into());
    }
    Ok((fixture, producer, verifications))
}
fn compact_environment(header: Value) -> Result<Value> {
    let mut result = header
        .as_object()
        .ok_or("Historical environment object")?
        .clone();
    let nodes = array(&header["nodes"]["items"])?;
    result.insert("nodes".into(),json!(nodes.iter().map(|n|json!({"name":n["metadata"]["name"],"runtime":n["status"]["nodeInfo"],"capacity":n["status"]["capacity"],"allocatable":n["status"]["allocatable"]})).collect::<Vec<_>>()));
    Ok(result.into())
}
fn matrix(trials: &[Value], controls: &BTreeSet<String>) -> Result<Value> {
    let mut cells = BTreeMap::<(u64, u64), Vec<f64>>::new();
    for t in trials {
        if t["kind"] == "healthy" && !controls.contains(text(&t["run"])?) {
            let seconds = t["producer"]["duration_s_including_gate"]
                .as_f64()
                .ok_or("Producer duration")?;
            if !seconds.is_finite() || seconds <= 0.0 {
                return Err("Nonpositive producer duration".into());
            }
            cells
                .entry((number(&t["rows"])?, number(&t["batch_entities"])?))
                .or_default()
                .push(number(&t["producer"]["acknowledged_events"])? as f64 / seconds);
        }
    }
    Ok(json!(cells.into_iter().map(|((entities,batch_entities),mut values)|{values.sort_by(f64::total_cmp);let n=values.len();let median=if n%2==1{values[n/2]}else{(values[n/2-1]+values[n/2])/2.0};json!({"entities":entities,"batch_entities":batch_entities,"repeats":n,"kafka_ack_events_per_s":{"median":median,"min":values[0],"max":values[n-1]}})}).collect::<Vec<_>>()))
}

pub fn curate(root: &Path) -> Result<Value> {
    let results = root.join("results");
    let cases = cases(&results)?;
    let mut output = load(&root.join("reports/QUALIFICATION.json"))?;
    let mut controls = BTreeSet::new();
    let mut markers = vec![results.join("control-case")];
    markers.extend(
        entries(&results.join("retired"))?
            .iter()
            .map(|p| p.join("control-case")),
    );
    for p in markers {
        if p.exists() {
            state::regular(&p)?;
            controls.insert(fs::read_to_string(p)?.trim().to_owned());
        }
    }
    let mut trials = vec![];
    let mut trial_runs = BTreeSet::new();
    let mut fault_outcomes = vec![];
    for path in matching(&results, "trial-", ".json")? {
        let mut trial = load(&path)?;
        let run = text(&trial["run"])?.to_owned();
        if !trial_runs.insert(run.clone()) {
            return Err("Duplicate historical trial run".into());
        }
        let case = cases.get(&run).ok_or("Trial has no retained source case")?;
        let (fixture, producer, verifications) = verify_case_metadata(case, &trial)?;
        let progress_path = results.join(format!("source-progress-{run}.json"));
        let progress = if trial["kind"] == "worker-loss" {
            Some(load(&progress_path)?)
        } else {
            None
        };
        let outage = progress
            .as_ref()
            .map(|p| -> Result<(u64, u64)> {
                Ok((
                    number(&p["outage_started_ns"])?,
                    number(&p["observed_before_return_ns"])?,
                ))
            })
            .transpose()?;
        let proof = stream_journal(&case.join("producer.jsonl"), &fixture, outage)?;
        if proof["acknowledged_events"] != producer["acknowledged_events"]
            || number(&producer["acknowledged_events"])? != number(&fixture["rows"])? * 4
        {
            return Err("Producer ACK counts differ from full journal replay".into());
        }
        if let Some(progress) = progress {
            if progress["acknowledged_events"] != proof["outage_acknowledged_events"]
                || progress["acknowledged_batches"] != proof["outage_acknowledged_batches"]
            {
                return Err("Outage ACK progress differs from source journal".into());
            }
            let fault = load(&results.join(format!("fault-{run}.json")))?;
            let verified = load(&results.join(format!("verified-during-outage-{run}.json")))?;
            if fault["state"]["Paused"] != true
                || fault["at_ns"] != progress["outage_started_ns"]
                || verified["passed"] != true
            {
                return Err("Missing native paused-worker/outage verification proof".into());
            }
            fault_outcomes.push(json!({"run":run,"fault":fault,"source_progress":progress,"verified_during_outage":verified,"replayed_acknowledged_events":proof["outage_acknowledged_events"]}));
        }
        trial["producer"] = producer;
        trial["verifications"] = json!(verifications);
        trial["source_compressibility"] = json!({"event_jsonl_bytes":proof["event_jsonl_bytes"],"gzip6_bytes":proof["gzip6_bytes"],"scope":"Actual ACK event JSONL, reference compressibility only; not native Pinot segment compression"});
        trial["sampled_resources"] = sampled(&results.join(format!("resources-{run}.jsonl")))?;
        trial["actor_counter_deltas"] = historical_deltas(&trial["before"], &trial["after"])?;
        let actors = trial["after"]["actors"]
            .as_object()
            .ok_or("Missing native after actors")?;
        let mut resources = Map::new();
        let mut allocation = Map::new();
        for (name, value) in actors {
            resources.insert(name.clone(), value["resources"].clone());
            let mut phases = Map::new();
            for phase in ["before", "after"] {
                let mut paths = Map::new();
                if let Some(text) = trial[phase]["actors"][name]["allocated_kib"].as_str() {
                    for line in text.lines() {
                        let (n, path) = line
                            .trim()
                            .split_once(char::is_whitespace)
                            .ok_or("Malformed allocated KiB")?;
                        paths.insert(
                            path.trim_start().to_owned(),
                            json!(
                                n.parse::<u64>()?
                                    .checked_mul(1024)
                                    .ok_or("Allocation overflow")?
                            ),
                        );
                    }
                }
                phases.insert(phase.into(), paths.into());
            }
            allocation.insert(name.clone(), phases.into());
        }
        trial["effective_resources"] = resources.into();
        trial["allocated_storage_bytes"] = allocation.into();
        trial["resource_window"] =
            json!({"start_ns":trial["before"]["at_ns"],"end_ns":trial["after"]["at_ns"]});
        trial
            .as_object_mut()
            .ok_or("Trial must be an object")?
            .remove("before");
        trial.as_object_mut().unwrap().remove("after");
        trial["application_cgroups"] = Value::Object(
            matching(case, "cgroup-", ".json")?
                .iter()
                .map(|p| {
                    Ok((
                        p.file_stem()
                            .ok_or("Capture stem")?
                            .to_str()
                            .ok_or("UTF8 capture")?
                            .to_owned(),
                        load(p)?,
                    ))
                })
                .collect::<Result<_>>()?,
        );
        if let Some(p) = matching(case, "filtered-queries-", ".json")?.last() {
            trial["filtered_queries"] = load(p)?;
        }
        trial["live_reader"] = reader_summary(&case.join("live-reader.jsonl"))?;
        trials.push(trial);
    }
    let mut failed = vec![];
    let mut incomplete = vec![];
    for (run, path) in &cases {
        if path.join("case-status.json").exists() {
            let mut status = load(&path.join("case-status.json"))?;
            if status["passed"] != true {
                status["run"] = json!(run);
                failed.push(status);
            } else if !trial_runs.contains(run) {
                return Err("Passing source case has no controller trial".into());
            }
        } else {
            incomplete.push(run);
        }
    }
    output["matrix"] = matrix(&trials, &controls)?;
    output["trials"] = json!(trials);
    output["failed_cases"] = json!(failed);
    output["incomplete_cases"] = json!(incomplete);
    output["cleanup"] = json!(
        matching(&results, "cleanup-", ".json")?
            .iter()
            .map(|p| load(p))
            .collect::<Result<Vec<_>>>()?
    );
    output["environment"] = Value::Object(
        matching(&results, "environment-", ".json")?
            .iter()
            .map(|p| {
                Ok((
                    p.file_stem()
                        .ok_or("Environment stem")?
                        .to_str()
                        .ok_or("UTF8 environment")?
                        .to_owned(),
                    compact_environment(load(p)?)?,
                ))
            })
            .collect::<Result<_>>()?,
    );
    output["historical_replay"] = json!({"scope":"Historical Python-era evidence replay only. No source/image identity is inferred from mutable current build receipts or new native runs.","preserved_workload_identity":"workload_build is the preserved QUALIFICATION report declaration, not independently authenticated per-case provenance","counter_scope":"Historical deltas retain original union-of-field arithmetic. Recorded equal epochs were not bracketed around capture; missing/changing fields or positive deltas do not newly establish process continuity or physical I/O.","numeric_parity":"Counts, verdicts, hashes, source identity, byte counts, numeric types and array order exact; two binary64 measurements may differ by at most four representable values (4 ULP). zlib6 gzip size is checked exactly; codec version changes must fail rather than relabel original results.","compression_library":{"backend":"flate2 with zlib","level":6,"container":"gzip","historical_zlib_version":"not recorded; byte-size parity is checked, no codec-version identity inferred"},"worker_loss_outcomes":fault_outcomes});
    Ok(output)
}

fn compare(expected: &Value, actual: &Value, path: &str) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in a {
                compare(
                    v,
                    b.get(k)
                        .ok_or_else(|| format!("Missing historical field {path}/{k}"))?,
                    &format!("{path}/{k}"),
                )?;
            }
            return Ok(());
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                compare(a, b, &format!("{path}/{i}"))?;
            }
            return Ok(());
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() && b.is_f64() => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            if a.is_finite()
                && b.is_finite()
                && a.is_sign_negative() == b.is_sign_negative()
                && a.to_bits().abs_diff(b.to_bits()) <= 4
            {
                return Ok(());
            }
        }
        _ => (),
    }
    Err(
        format!("Historical replay differs at {path}: expected {expected}, observed {actual}")
            .into(),
    )
}
fn gate(root: &Path, output: &Value) -> Result<()> {
    let historical = load(&root.join("reports/QUALIFICATION.json"))?;
    if historical["trials"].as_array().is_none_or(Vec::is_empty) {
        return Err("Historical report has no declared trial cohort; no legacy qualification can be replayed".into());
    }
    if output["trials"].as_array().is_none_or(Vec::is_empty) {
        return Err("Historical raw trial cohort is absent or incomplete".into());
    }
    compare(&historical, output, "")
}
pub fn replay(root: &Path) -> Result<()> {
    if !legacy_footprints(root)? {
        return Err(
            "Historical raw evidence unavailable; streaming historical replay was not performed"
                .into(),
        );
    }
    let output = curate(root)?;
    gate(root, &output)?;
    println!(
        "Historical Pinot streaming replay passed: exact ACK/event bytes/gzip/verdict/source fields, binary64 measurements within 4 ULP; no new performance qualification"
    );
    Ok(())
}
fn legacy_footprints(root: &Path) -> Result<bool> {
    let results = root.join("results");
    for name in ["cases", "retired", "workload-image.json", "control-case"] {
        match fs::symlink_metadata(results.join(name)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(entries(&results)?.iter().any(|path| {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                [
                    "trial-",
                    "resources-",
                    "environment-",
                    "cleanup-",
                    "fault-",
                    "source-progress-",
                    "verified-during-outage-",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            })
    }))
}
fn publication_payload(root: &Path) -> Result<Value> {
    let legacy = legacy_footprints(root)?;
    let mut output = if legacy {
        let output = curate(root)?;
        gate(root, &output)?;
        output
    } else {
        json!({"historical_evidence":{"status":"raw-unavailable","raw_replayed":false,"historical_parity_established":false,
            "report_path":"reports/QUALIFICATION.json","report_sha256":state::hash_file(&root.join("reports/QUALIFICATION.json"))?,
            "scope":"Tracked historical qualification is referenced only. Its ignored raw journals/captures are absent; no historical ACK, gzip, numeric or source replay was performed. Current identities are not assigned to historical runs."}})
    };
    let native = crate::native_report::summary(root)?;
    let generations = native["generations"]
        .as_array()
        .ok_or("Native generation summary missing")?;
    if (!legacy && generations.is_empty())
        || generations.iter().any(|generation| {
            generation["complete_native_body_evidence"] != true
                || generation["cases"].as_array().is_none_or(Vec::is_empty)
        })
    {
        return Err("No complete native source evidence, or native generations remain incomplete; report publication blocked".into());
    }
    output["native_runs"] = native;
    Ok(output)
}
pub fn publish(root: &Path) -> Result<()> {
    let output = publication_payload(root)?;
    let mut bytes = serde_json::to_vec_pretty(&output)?;
    bytes.push(b'\n');
    state::replace_file(&root.join("results/native-report.json"), &bytes)
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
