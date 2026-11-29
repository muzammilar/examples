//! Read-only reduction of the retained Python-era cohort. Historical source
//! identity is preserved from its published manifest, never from a current build.
use crate::{Result, state};
use chrono::DateTime;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

fn read(path: &Path) -> Result<Value> {
    state::read_json(path)
}
fn hash(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut paths = fs::read_dir(path)?
        .map(|item| item.map(|entry| entry.path()))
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
fn rows(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    BufReader::new(fs::File::open(path)?)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect()
}
fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .ok_or_else(|| "Expected string in retained evidence".into())
}
fn integer(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| "Expected nonnegative integer in retained evidence".into())
}
fn array(value: &Value) -> Result<&Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| "Expected array in retained evidence".into())
}

pub(crate) fn case_directories(results: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut roots = vec![results.join("cases")];
    roots.extend(
        entries(&results.join("retired"))?
            .into_iter()
            .map(|p| p.join("cases")),
    );
    let mut cases = BTreeMap::new();
    let mut resolved = BTreeSet::new();
    for root in roots {
        for path in entries(&root)? {
            if !path.join("fixture.json").is_file() {
                continue;
            }
            let name = path
                .file_name()
                .ok_or("Case has no identity")?
                .to_str()
                .ok_or("Non-UTF8 case identity")?
                .to_owned();
            if cases.contains_key(&name) || !resolved.insert(fs::canonicalize(&path)?) {
                return Err(format!("Duplicate case identity/path: {}", path.display()).into());
            }
            cases.insert(name, path);
        }
    }
    Ok(cases)
}
fn count<'a>(values: impl Iterator<Item = &'a Value>, field: &str) -> Result<Value> {
    let mut totals = BTreeMap::<String, u64>::new();
    for value in values {
        *totals.entry(string(&value[field])?.to_owned()).or_default() += 1;
    }
    Ok(serde_json::to_value(totals)?)
}
fn latency(mut values: Vec<u64>) -> Value {
    values.sort_unstable();
    if values.is_empty() {
        return json!({"count":0,"unit":"us"});
    }
    let mut result =
        json!({"count":values.len(),"unit":"us","min":values[0],"max":values[values.len()-1]});
    for (name, numerator, denominator) in [
        ("p50", 1, 2),
        ("p95", 95, 100),
        ("p99", 99, 100),
        ("p999", 999, 1000),
    ] {
        result[name] = json!(values[(values.len() * numerator).div_ceil(denominator) - 1]);
    }
    result
}
fn case_report(directory: &Path) -> Result<Value> {
    let mut journal = rows(&directory.join("writer.jsonl"))?;
    journal.extend(rows(&directory.join("multipart.jsonl"))?);
    let reads = rows(&directory.join("live-reader.jsonl"))?;
    let mut stamps = Vec::new();
    let mut acknowledged_bytes = 0;
    let mut ambiguous = Vec::new();
    for row in &journal {
        match string(&row["outcome"])? {
            "ack" => {
                stamps.push(integer(&row["at_ns"])?);
                acknowledged_bytes += integer(&row["item"]["bytes"])?;
            }
            "invoked" => (),
            _ => ambiguous.push(row.clone()),
        }
    }
    stamps.sort_unstable();
    let max_gap = stamps
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .unwrap_or(0);
    let kinds: BTreeSet<_> = reads
        .iter()
        .map(|r| string(&r["kind"]))
        .collect::<Result<_>>()?;
    let mut live_reads = Map::new();
    for kind in kinds {
        let selected: Vec<_> = reads.iter().filter(|r| r["kind"] == kind).collect();
        let values = selected
            .iter()
            .filter(|r| r["result"] == "ok")
            .map(|r| integer(&r["latency_us"]))
            .collect::<Result<Vec<_>>>()?;
        live_reads.insert(kind.to_owned(), json!({"outcomes":count(selected.into_iter(),"result")?,"success_latency":latency(values)}));
    }
    let mut result = json!({
        "run":directory.file_name().ok_or("Case name missing")?.to_str().ok_or("Non-UTF8 case")?,
        "status":read(&directory.join("case-status.json"))?,"fixture":read(&directory.join("fixture.json"))?,
        "journal_sha256":hash(&directory.join("writer.jsonl"))?,"outcomes":count(journal.iter(),"outcome")?,
        "acknowledged_bytes":acknowledged_bytes,"max_ack_gap_s":max_gap as f64/1e9,"ambiguous":ambiguous,"live_reads":live_reads
    });
    for name in [
        "writer-done",
        "fault",
        "replacement-om",
        "repaired-while-target-down",
        "recovered-membership",
        "source-progress",
    ] {
        let path = directory.join(format!("{name}.json"));
        if path.exists() {
            result[name] = read(&path)?;
        }
    }
    if let Some(path) = matching(directory, "verify-", ".json")?.last() {
        result["final_logical_verification"] = read(path)?;
    }
    let mut disk = BTreeMap::<String, Vec<u64>>::new();
    let path = directory.join("disk-samples.tsv");
    if path.exists() {
        for line in fs::read_to_string(path)?.lines() {
            let parts: Vec<_> = line.split('\t').collect();
            if parts.len() >= 3
                && !parts[2].is_empty()
                && parts[2].bytes().all(|b| b.is_ascii_digit())
            {
                disk.entry(parts[1].to_owned()).or_default().push(
                    parts[2]
                        .parse::<u64>()?
                        .checked_mul(1024)
                        .ok_or("Disk allocation overflow")?,
                );
            }
        }
    }
    result["allocated_data_directory_bytes_including_logs_and_metadata"] = serde_json::to_value(disk.into_iter().map(|(role,values)| (role,json!({"min":values.iter().min(),"max":values.iter().max(),"last":values.last()}))).collect::<BTreeMap<_,_>>())?;
    Ok(result)
}

// Keep CPU's historical float-before-subtraction arithmetic and integer byte
// counters separate. Changing this would silently change published numbers.
#[derive(Clone, Copy)]
enum Counter {
    Integer(u64),
    Float(f64),
}
impl Counter {
    fn value(self) -> Value {
        match self {
            Self::Integer(n) => json!(n),
            Self::Float(n) => json!(n),
        }
    }
    fn float(self) -> f64 {
        match self {
            Self::Integer(n) => n as f64,
            Self::Float(n) => n,
        }
    }
    fn delta(self, previous: Self) -> (Self, bool) {
        match (self, previous) {
            (Self::Integer(b), Self::Integer(a)) => {
                if b < a {
                    (Self::Integer(b), true)
                } else {
                    (Self::Integer(b - a), false)
                }
            }
            _ => {
                let delta = self.float() - previous.float();
                if delta < 0.0 {
                    (self, true)
                } else {
                    (Self::Float(delta), false)
                }
            }
        }
    }
    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => Self::Integer(a + b),
            _ => Self::Float(self.float() + other.float()),
        }
    }
}
fn counters(value: &Value) -> Result<BTreeMap<String, Counter>> {
    let mut values = BTreeMap::new();
    let cpu = value
        .pointer("/cpu_stats/cpu_usage/total_usage")
        .map(integer)
        .transpose()?
        .unwrap_or(0);
    values.insert("cpu_core_s".into(), Counter::Float(cpu as f64 / 1e9));
    for direction in ["rx", "tx"] {
        let key = format!("{direction}_bytes");
        let mut total = 0;
        if let Some(networks) = value["networks"].as_object() {
            for network in networks.values() {
                total += integer(&network[&key])?;
            }
        }
        values.insert(
            format!("network_{direction}_bytes"),
            Counter::Integer(total),
        );
    }
    for (metric, unit) in [
        ("io_service_bytes_recursive", "bytes"),
        ("io_serviced_recursive", "ios"),
    ] {
        if let Some(records) = value["blkio_stats"][metric].as_array() {
            for record in records {
                let key = format!("disk_{}_{}", string(&record["op"])?.to_lowercase(), unit);
                let counter = Counter::Integer(integer(&record["value"])?);
                values
                    .entry(key)
                    .and_modify(|n| *n = n.add(counter))
                    .or_insert(counter);
            }
        }
    }
    Ok(values)
}
fn timestamp(text: &str) -> Result<f64> {
    let parsed = DateTime::parse_from_rfc3339(text)?;
    // Python's reference truncated Docker fractional seconds to microseconds.
    Ok(parsed.timestamp() as f64 + parsed.timestamp_subsec_micros() as f64 / 1e6)
}
struct Actor {
    name: Value,
    samples: u64,
    peak: u64,
    memory_sum: u64,
    first: f64,
    last_stamp: f64,
    last: BTreeMap<String, Counter>,
    totals: BTreeMap<String, Counter>,
    resets: u64,
    min: Option<f64>,
    max: Option<f64>,
}
fn resource_report(path: &Path) -> Result<Value> {
    let mut environment = Value::Null;
    let mut actors = Vec::<Actor>::new();
    let mut indices = BTreeMap::<String, usize>::new();
    let mut aggregate_peak = 0;
    for row in rows(path)? {
        if row["type"] == "environment" {
            environment = row;
            continue;
        }
        let actor_rows = array(&row["actors"])?;
        let mut aggregate = 0;
        for actor in actor_rows {
            aggregate += actor
                .pointer("/counters/memory_stats/usage")
                .map(integer)
                .transpose()?
                .unwrap_or(0);
        }
        aggregate_peak = aggregate_peak.max(aggregate);
        for actor in actor_rows {
            if actor.get("counters").is_none() {
                continue;
            }
            let id = string(&actor["id"])?;
            let native = &actor["counters"];
            let memory = native
                .pointer("/memory_stats/usage")
                .map(integer)
                .transpose()?
                .unwrap_or(0);
            let stamp = timestamp(string(&native["read"])?)?;
            let values = counters(native)?;
            if let Some(index) = indices.get(id) {
                let record = &mut actors[*index];
                for (key, value) in &values {
                    if let Some(previous) = record.last.get(key) {
                        let (delta, reset) = value.delta(*previous);
                        record.resets += u64::from(reset);
                        record
                            .totals
                            .entry(key.clone())
                            .and_modify(|total| *total = total.add(delta))
                            .or_insert(delta);
                    }
                }
                let cpu = values["cpu_core_s"].float();
                let previous = record.last["cpu_core_s"].float();
                if stamp > record.last_stamp && cpu >= previous {
                    let utilization = 100.0 * (cpu - previous) / (stamp - record.last_stamp);
                    record.min = Some(record.min.map_or(utilization, |n| n.min(utilization)));
                    record.max = Some(record.max.map_or(utilization, |n| n.max(utilization)));
                }
                record.samples += 1;
                record.memory_sum += memory;
                record.peak = record.peak.max(memory);
                record.last_stamp = stamp;
                record.last = values;
            } else {
                indices.insert(id.to_owned(), actors.len());
                actors.push(Actor {
                    name: actor["names"][0].clone(),
                    samples: 1,
                    peak: memory,
                    memory_sum: memory,
                    first: stamp,
                    last_stamp: stamp,
                    last: values,
                    totals: BTreeMap::new(),
                    resets: 0,
                    min: None,
                    max: None,
                });
            }
        }
    }
    if environment.is_null() {
        return Err("Resource evidence has no environment header".into());
    }
    let mut summaries = Vec::new();
    for actor in actors {
        let duration = actor.last_stamp - actor.first;
        let cpu = actor.totals.get("cpu_core_s").map_or(0.0, |n| n.float());
        let mut summary = json!({"name":actor.name,"samples":actor.samples,"peak_memory_bytes":actor.peak,"observed_s":duration,
            "sampled_mean_memory_bytes":actor.memory_sum as f64/actor.samples as f64,
            "counter_deltas":actor.totals.into_iter().map(|(k,v)|(k,v.value())).collect::<Map<_,_>>()});
        if duration > 0.0 {
            summary["cpu_utilization_pct_one_core_average"] = json!(100.0 * cpu / duration);
        }
        if let Some(min) = actor.min {
            summary["cpu_utilization_pct_one_core_min"] = json!(min);
        }
        if let Some(max) = actor.max {
            summary["cpu_utilization_pct_one_core_max"] = json!(max);
        }
        if actor.resets > 0 {
            summary["counter_resets"] = json!(actor.resets);
        }
        summaries.push(summary);
    }
    Ok(
        json!({"raw":path.file_name().ok_or("Resource filename missing")?.to_str().ok_or("Non-UTF8 resource filename")?,"environment":environment,
        "sampled_aggregate_memory_peak_bytes":aggregate_peak,"actors":summaries,
        "limits":["Sample-window deltas exclude startup and exit outside observation. Decreasing counters are treated as restarts and the new counter is accumulated; reset intervals have no CPU utilization estimate.",
        "Short-lived actors may be missed; use native pre-exit cgroup counters as well.","CPU utilization is interval-average percent of one core; short spikes may be missed.","Docker disk bytes are not device I/O latency; absent counters are unavailable, not zero."]}),
    )
}
fn io_counters(text: &str) -> Result<BTreeMap<String, i64>> {
    let mut counters = BTreeMap::new();
    for line in text.lines() {
        for field in line.split_whitespace().skip(1) {
            let (key, value) = field.split_once('=').ok_or("Invalid cgroup I/O field")?;
            *counters.entry(key.to_owned()).or_default() += value.parse::<i64>()?;
        }
    }
    Ok(counters)
}
pub(crate) fn native_io(value: &Value) -> Result<Value> {
    let mut result = Map::new();
    for (role, before) in value["before"]
        .as_object()
        .ok_or("Missing native I/O before snapshot")?
    {
        let after = &value["after"][role];
        if before["container_id"] != after["container_id"]
            || before["started_at"] != after["started_at"]
        {
            return Err("I/O counter epoch changed".into());
        }
        let a = io_counters(string(&before["io_stat"])?)?;
        let b = io_counters(string(&after["io_stat"])?)?;
        let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
        let seconds = (integer(&after["observed_at_ns"])? as i128
            - integer(&before["observed_at_ns"])? as i128) as f64
            / 1e9;
        if seconds <= 0.0 {
            return Err("Nonpositive native I/O observation interval".into());
        }
        let mut delta = Map::new();
        let mut rates = Map::new();
        for key in keys {
            let difference = b.get(key).unwrap_or(&0) - a.get(key).unwrap_or(&0);
            if difference < 0 {
                return Err("I/O counters decreased".into());
            }
            delta.insert(key.clone(), json!(difference));
            rates.insert(key.clone(), json!(difference as f64 / seconds));
        }
        result.insert(
            role.clone(),
            json!({"observed_s":seconds,"counter_deltas":delta,"per_second":rates}),
        );
    }
    Ok(Value::Object(result))
}

pub fn curate(root: &Path) -> Result<Value> {
    let results = root.join("results");
    // These declarations belong to the retained historical publication. In
    // particular, .build/image-source.sha256 may now identify another binary.
    let mut output = read(&root.join("reports/QUALIFICATION.json"))?;
    if output["built_source_sha256"]
        .as_str()
        .is_none_or(str::is_empty)
    {
        return Err("Historical source manifest missing".into());
    }
    output["cases"] = Value::Array(
        case_directories(&results)?
            .into_values()
            .map(|path| case_report(&path))
            .collect::<Result<_>>()?,
    );
    let mut resources = Vec::new();
    for path in matching(&results, "resources-", ".jsonl")? {
        let file = fs::File::open(&path)?;
        let first = BufReader::new(file)
            .lines()
            .next()
            .ok_or("Empty resource evidence")??;
        let header: Value = serde_json::from_str(&first)?;
        if matches!(
            header["command"][1].as_str(),
            Some(
                "up-case"
                    | "om-failover-case"
                    | "datanode-loss-case"
                    | "rolling-restart-case"
                    | "replica-check-case"
            )
        ) {
            resources.push(resource_report(&path)?);
        }
    }
    output["resources"] = json!(resources);
    let io = matching(&results, "native-verification-io-", ".json")?
        .pop()
        .ok_or("Missing native I/O evidence")?;
    output["native_cgroup_io_during_final_full_readback"] = native_io(&read(&io)?)?;
    for (key, prefix) in [
        ("native_replica_checks", "replica-summary-"),
        ("metadata_rolling_restarts", "metadata-rolling-restart-"),
    ] {
        output[key] = Value::Array(
            matching(&results, prefix, ".json")?
                .iter()
                .map(|p| read(p))
                .collect::<Result<_>>()?,
        );
    }
    output["cleanup"] = Value::Array(
        entries(&results.join("retired"))?
            .iter()
            .map(|p| p.join("cleanup-complete.json"))
            .filter(|p| p.exists())
            .map(|p| read(&p))
            .collect::<Result<_>>()?,
    );
    let captures=matching(&results,"native-resource-",".jsonl")?.iter().map(|path| Ok(json!({"path":path.strip_prefix(root)?.to_str().ok_or("Non-UTF8 native capture path")?,"sha256":hash(path)?,"scope":"Raw native-controller capture; not reduced with the Python-era arithmetic or attributed to historical cases"}))).collect::<Result<Vec<_>>>()?;
    output["native_controller_replay"] = json!({"historical_read_only_replay":true,"historical_source_verified_against_current_build":false,
        "source_identity_scope":"Historical built_source_sha256 is the preserved QUALIFICATION report manifest, not independently established per-case provenance and not the current controller/workload build.",
        "historical_resource_epochs_qualified":false,
        "numeric_parity":"Counts, verdicts, hashes, identities, object fields and array ordering are exact. Recomputed binary64 measurements may differ from the historical Python/JSON result by at most four representable values (4 ULP); historical files are never changed. This rounding allowance does not qualify performance or counter epochs.",
        "resource_scope":"Original numeric arithmetic is preserved: historical decreases accumulate the new counter. Positive deltas cannot exclude process restarts; original configuration observations are not bracketed epoch witnesses. No new CPU/I/O/resource-efficiency qualification follows from replay.",
        "qualification_scope":"Offline evidence reduction only. Negative outcomes remain negative; no new lifecycle, fault injection, durability or comparative performance result is established.","native_resource_captures":captures});
    Ok(output)
}
pub fn publish(root: &Path) -> Result<()> {
    let mut output = publication_payload(root)?;
    output["native_publisher_source"] = json!({"source":crate::source::controller_source(root)?,"scope":"Report-publishing binary only; generation source identity remains in each original receipt"});
    let mut bytes = serde_json::to_vec_pretty(&output)?;
    bytes.push(b'\n');
    state::replace_file(&root.join("results/native-report.json"), &bytes)
}
pub fn replay(root: &Path) -> Result<()> {
    if !legacy_footprints(root)? {
        return Err(
            "Historical raw evidence unavailable; historical replay was not performed".into(),
        );
    }
    let actual = curate(root)?;
    verify_historical(root, &actual)?;
    println!(
        "Historical Ozone counts/verdicts/source identities match exactly; binary64 measurements match within 4 ULP. Current-source attribution and epoch qualification remain unavailable"
    );
    Ok(())
}
fn legacy_footprints(root: &Path) -> Result<bool> {
    let results = root.join("results");
    for name in ["cases", "retired"] {
        match fs::symlink_metadata(results.join(name)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(entries(&results)?.iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                [
                    "native-verification-io-",
                    "resources-",
                    "replica-summary-",
                    "metadata-rolling-restart-",
                    "cleanup-",
                    "environment-",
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
        verify_historical(root, &output)?;
        output
    } else {
        json!({"historical_evidence":{"status":"raw-unavailable","raw_replayed":false,"historical_parity_established":false,
            "report_path":"reports/QUALIFICATION.json","report_sha256":hash(&root.join("reports/QUALIFICATION.json"))?,
            "scope":"Tracked historical qualification is referenced only. Its ignored raw evidence is absent; no historical numeric, verdict or source replay was performed and no current identity is assigned to it."}})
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
        return Err("No complete native source evidence, or a native generation remains incomplete; report publication blocked".into());
    }
    output["native_controller_runs"] = native;
    Ok(output)
}
fn verify_historical(root: &Path, actual: &Value) -> Result<()> {
    let historical = read(&root.join("reports/QUALIFICATION.json"))?;
    for (key, value) in historical
        .as_object()
        .ok_or("Historical qualification is not an object")?
    {
        compare_historical(
            value,
            actual
                .get(key)
                .ok_or_else(|| format!("Historical report field missing: {key}"))?,
            key,
        )?;
    }
    Ok(())
}

fn compare_historical(expected: &Value, actual: &Value, path: &str) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) if a.len() == b.len() => {
            for (key, value) in a {
                compare_historical(
                    value,
                    b.get(key)
                        .ok_or_else(|| format!("Historical field missing: {path}/{key}"))?,
                    &format!("{path}/{key}"),
                )?;
            }
            return Ok(());
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                compare_historical(a, b, &format!("{path}/{index}"))?;
            }
            return Ok(());
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() && b.is_f64() => {
            let a = a.as_f64().ok_or("Invalid historical binary64 value")?;
            let b = b.as_f64().ok_or("Invalid replay binary64 value")?;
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
        format!("Historical raw replay differs at {path}: expected {expected}, observed {actual}")
            .into(),
    )
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
