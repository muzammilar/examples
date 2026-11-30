//! Independently verify read bodies and assign reads to native ZFS phases.
use super::{
    entries, field, file, hex_digest, invalid, number, parse, read_rows, require_dir, required,
    required_bytes,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path};

const MIB: u64 = 1024 * 1024;
const READ_SCOPE: &str = "Complete 64 MiB SHA256 read, including hashing; shared guest monotonic clock bounds native-action overlap. Small-sample p99 is effectively maximum.";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Record {
    Read(Reading),
    ReaderStopped,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Reading {
    result: String,
    actual: Value,
    phase_start: String,
    phase_end: String,
    elapsed_ns: u64,
    started_monotonic_ns: u64,
    ended_monotonic_ns: u64,
}

impl Reading {
    fn within(&self, left: u64, right: u64) -> bool {
        left <= self.started_monotonic_ns
            && self.started_monotonic_ns <= self.ended_monotonic_ns
            && self.ended_monotonic_ns <= right
    }
}

#[derive(Deserialize)]
struct Action {
    command: Vec<String>,
    exit_code: u64,
    started_monotonic_ns: u64,
    ended_monotonic_ns: u64,
}

#[derive(Default)]
struct ReadProfile {
    times: Vec<f64>,
    failures: usize,
    mismatches: usize,
}

impl ReadProfile {
    fn add(&mut self, reading: &Reading) {
        match reading.result.as_str() {
            "ok" => self.times.push(reading.elapsed_ns as f64 / 1e6),
            "fail" => self.failures += 1,
            "mismatch" => self.mismatches += 1,
            _ => {}
        }
    }

    fn summarize(mut self, scope: &str) -> Value {
        self.times.sort_unstable_by(f64::total_cmp);
        let count = self.times.len();
        let (mean, median, p99) = if count == 0 {
            (None, None, None)
        } else {
            let (mut hi, mut lo) = (0.0_f64, 0.0);
            // Compensated total and an FMA remainder avoid a second rounding of the mean.
            for &duration in &self.times {
                let rounded = hi + duration;
                lo += if hi >= duration {
                    (hi - rounded) + duration
                } else {
                    (duration - rounded) + hi
                };
                hi = rounded;
            }
            let n = count as f64;
            let initial = hi / n;
            let mean = initial + ((-initial).mul_add(n, hi) + lo) / n;
            let middle = count / 2;
            let median = if count.is_multiple_of(2) {
                (self.times[middle - 1] + self.times[middle]) / 2.0
            } else {
                self.times[middle]
            };
            (
                Some(mean),
                Some(median),
                Some(self.times[(n * 0.99).ceil() as usize - 1]),
            )
        };
        json!({"ok":count, "fail":self.failures,"mismatch":self.mismatches,
            "mean_ms":mean,"p50_ms":median,"p99_ms":p99,"scope":scope})
    }
}

fn read_profiles(readings: &[&Reading]) -> Value {
    let mut phases = BTreeMap::<&str, ReadProfile>::new();
    for &reading in readings {
        let phase = phases.entry(&reading.phase_start).or_default();
        if reading.phase_start == reading.phase_end {
            phase.add(reading);
        }
    }
    json!(
        phases
            .into_iter()
            .map(|(phase, profile)| (phase, profile.summarize(READ_SCOPE)))
            .collect::<BTreeMap<_, _>>()
    )
}

fn native_profiles(readings: &[&Reading], actions: &[Action]) -> io::Result<Value> {
    if actions.iter().any(|action| {
        action.exit_code != 0
            || action.started_monotonic_ns > action.ended_monotonic_ns
            || action.command.len() < 2
    }) {
        return Err(invalid("Native phase evidence incomplete or failed"));
    }
    let interval = |kind: &str| -> io::Result<_> {
        let mut selected = actions.iter().filter(|action| action.command[1] == kind);
        let first = selected
            .next()
            .ok_or_else(|| invalid(format!("Missing native {kind} interval")))?;
        Ok(selected.fold(
            (first.started_monotonic_ns, first.ended_monotonic_ns),
            |(start, end), action| {
                (
                    start.min(action.started_monotonic_ns),
                    end.max(action.ended_monotonic_ns),
                )
            },
        ))
    };
    let (offline_start, offline_end) = interval("offline")?;
    let (replace_start, replace_end) = interval("replace")?;
    let (scrub_start, scrub_end) = interval("scrub")?;
    let edges = [
        ("baseline", 0, offline_start),
        ("fault-injection", offline_start, offline_end),
        ("degraded", offline_end, replace_start),
        ("replacement-workflow", replace_start, replace_end),
        ("post-replacement-verification", replace_end, scrub_start),
        ("scrub", scrub_start, scrub_end),
        ("after-scrub", scrub_end, 1_u64 << 63),
    ];
    if edges.iter().any(|(_, left, right)| left > right) {
        return Err(invalid("Native operations are not serial and ordered"));
    }

    let mut phases = BTreeMap::<_, ReadProfile>::new();
    for &reading in readings {
        let phase = edges
            .iter()
            .find(|(_, left, right)| reading.within(*left, *right))
            .map_or("spans-transition", |(name, _, _)| *name);
        phases.entry(phase).or_default().add(reading);
    }
    let mut summary = BTreeMap::new();
    for (phase, left, right) in edges {
        let profile = phases.remove(phase);
        if matches!(
            phase,
            "baseline" | "degraded" | "replacement-workflow" | "scrub" | "after-scrub"
        ) && !profile
            .as_ref()
            .is_some_and(|profile| !profile.times.is_empty())
        {
            return Err(invalid(format!(
                "Actual native phase lacks successful independent reads: {phase}"
            )));
        }
        let scope = if profile.is_some() {
            READ_SCOPE
        } else {
            "No complete read wholly inside this native interval; transition-spanning reads are separate, not zero latency."
        };
        let mut value = profile.unwrap_or_default().summarize(scope);
        value["native_started_monotonic_ns"] = json!((left != 0).then_some(left));
        value["native_ended_monotonic_ns"] = json!((right != 1_u64 << 63).then_some(right));
        summary.insert(phase, value);
    }
    if let Some(profile) = phases.remove("spans-transition") {
        summary.insert("spans-transition", profile.summarize(READ_SCOPE));
    }
    Ok(json!(summary))
}

fn fio(value: &Value, direction: &str, bytes: u64) -> io::Result<Value> {
    let jobs = field(value, "jobs")?
        .as_array()
        .filter(|jobs| !jobs.is_empty())
        .ok_or_else(|| invalid("fio result contains no jobs"))?;
    let total = jobs.iter().try_fold(0_u64, |total, job| {
        if number(job, "error")? != 0 {
            return Err(invalid("fio reported a job error"));
        }
        total
            .checked_add(number(field(job, direction)?, "io_bytes")?)
            .ok_or_else(|| invalid("fio byte total overflow"))
    })?;
    if total != bytes {
        return Err(invalid(
            "fio did not process the complete expected byte range",
        ));
    }
    let job = &jobs[0];
    let fs = field(job, direction)?;
    Ok(json!({
        "bytes": field(fs,"io_bytes")?, "operations": field(fs,"total_ios")?,
        "iops": field(fs,"iops")?, "runtime_ms": field(fs,"runtime")?,
        "completion_latency_ns":fs.get("clat_ns"),"fsync":job.get("sync"),
        "job_user_cpu_percent":job.get("usr_cpu"),"job_system_cpu_percent":job.get("sys_cpu"),
        "scope":"Native fio job over entire fault/verification workload. Buffered write completion is not individual durable commit; fsync statistics separate. No per-phase write latency history or per-flush external ACK journal. Diagnostic, not capacity.",
    }))
}

pub(super) fn summarize(path: &Path) -> io::Result<Value> {
    require_dir(path)?;
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid case ID"))?;
    if file(&path.join("failure.json"))?.is_some()
        || file(&path.join("cleanup-failure.json"))?.is_some()
    {
        return Err(invalid(format!("Failed case cannot qualify: {id}")));
    }
    let result_path = path.join("result.json");
    let result_bytes = required_bytes(&result_path)?;
    let result: Value = parse(&result_bytes, &result_path)?;
    let acknowledged: Value = required(&path.join("immutable-ack.json"))?;
    let history_path = path.join("reader.jsonl");
    let history_bytes = required_bytes(&history_path)?;
    let records = read_rows::<Record>(&history_bytes, &history_path)?;
    let readings: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Read(reading) => Some(reading),
            _ => None,
        })
        .collect();
    if readings.is_empty() || !matches!(records.last(), Some(Record::ReaderStopped)) {
        return Err(invalid("Reader history incomplete"));
    }
    if readings
        .iter()
        .any(|reading| reading.result != "ok" || reading.actual != acknowledged)
    {
        return Err(invalid(
            "Immutable body differs from durable external acknowledgement",
        ));
    }
    let summary = read_profiles(&readings);
    if *field(&result, "read_summary")? != summary {
        return Err(invalid("Read summary differs from raw history"));
    }
    for phase in [
        "baseline",
        "degraded",
        "replacement",
        "repaired",
        "after-scrub",
    ] {
        if summary[phase]["ok"].as_u64().unwrap_or(0) == 0 {
            return Err(invalid(format!(
                "Missing continuous observation phase: {phase}"
            )));
        }
    }
    let replacement = field(&result, "replacement_native_intervals")?;
    let intervals: Vec<Action> =
        serde_json::from_value(replacement.clone()).map_err(io::Error::other)?;
    for action in &intervals {
        if action.exit_code != 0
            || !readings.iter().any(|reading| {
                reading.within(action.started_monotonic_ns, action.ended_monotonic_ns)
            })
        {
            return Err(invalid(
                "Replacement interval lacks successful complete read",
            ));
        }
    }
    let bytes = number(&result, "data_mib")?
        .checked_mul(MIB)
        .ok_or_else(|| invalid("Invalid data size"))?;
    let write = fio(field(&result, "write_fio")?, "write", bytes)?;
    let verified = fio(field(&result, "verification_fio")?, "read", bytes)?;
    let after = field(&result, "after")?;
    if after["health"] != "ONLINE"
        || !after["status"]
            .as_str()
            .is_some_and(|status| status.contains("No known data errors"))
    {
        return Err(invalid("Native redundancy/scrub health not restored"));
    }
    let actions = entries(path)?
        .into_iter()
        .filter(|entry| {
            entry
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("action-") && name.ends_with(".json"))
        })
        .map(|entry| required(&entry))
        .collect::<io::Result<Vec<Action>>>()?;
    let native = native_profiles(&readings, &actions)?;
    Ok(json!({
        "id":id,"config":required::<Value>(&path.join("config.json"))?, "immutable_ack":acknowledged,
        "controller_tagged_read_summary":summary,"native_read_phase_summary":native,
        "read_phase_scope":"Canonical phases derived from same-guest native-command monotonic intervals. Reads spanning transitions remain separately counted; controller tags can lag native changes. Resource phase brackets additionally include SSH/controller overhead.",
        "successful_immutable_reads":readings.len(),"native_replacement_intervals":replacement,
        "replacement_seconds_including_controller":field(&result,"replacement_seconds")?,
        "scrub_seconds_including_controller":field(&result,"scrub_seconds")?,
        "payload_file":field(&result,"file")?,"verified_payload_bytes":bytes,
        "fio_write":write,"fio_verification_read":verified,
        "bytes_progressed_while_degraded":field(&result,"bytes_progressed_while_degraded")?,
        "faulted_members":field(&result,"faulted_members")?, "before":field(&result,"before")?,
        "degraded":field(&result,"degraded")?, "after":after, "compression":field(&result,"compression")?,
        "raw_result_sha256":hex_digest(&result_bytes),"read_history_sha256":hex_digest(&history_bytes),
    }))
}

#[cfg(test)]
#[test]
fn replacement_must_have_a_complete_native_interval_read() -> io::Result<()> {
    let actions =
        [("offline", 10, 20), ("replace", 30, 40), ("scrub", 50, 60)].map(|(kind, start, end)| {
            Action {
                command: vec!["zpool".into(), kind.into()],
                exit_code: 0,
                started_monotonic_ns: start,
                ended_monotonic_ns: end,
            }
        });
    let records = [
        (1, 2),
        (13, 15),
        (22, 23),
        (33, 35),
        (41, 44),
        (51, 55),
        (61, 65),
        (9, 12),
    ]
    .map(|(start, end)| Reading {
        result: "ok".into(),
        actual: Value::Null,
        phase_start: "baseline".into(),
        phase_end: "baseline".into(),
        elapsed_ns: end - start,
        started_monotonic_ns: start,
        ended_monotonic_ns: end,
    });
    let mut selected = records.iter().collect::<Vec<_>>();
    let report = native_profiles(&selected, &actions)?;
    assert_eq!(report["fault-injection"]["ok"], 1);
    assert_eq!(report["spans-transition"]["ok"], 1);
    assert_eq!(report["replacement-workflow"]["ok"], 1);
    selected.retain(|record| record.started_monotonic_ns != 33);
    assert!(
        native_profiles(&selected, &actions)
            .unwrap_err()
            .to_string()
            .contains("replacement-workflow")
    );
    Ok(())
}
