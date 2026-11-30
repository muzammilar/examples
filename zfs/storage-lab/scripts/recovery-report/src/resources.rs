//! Reduce host-captured cgroup samples for a lifecycle run and its fault phases.
use super::{
    LIMIT, hex_digest, invalid, owned_directory, read_rows, require_dir, required, required_bytes,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::Path,
};

const IO_FIELDS: [&str; 4] = ["rbytes", "wbytes", "rios", "wios"];
const SCOPE: &str = "Whole container cgroup, including QEMU/all guest threads and probe costs. About 1 s plus sequential probe intervals; native timestamps retained. CPU excludes initial/final edges and reset gaps; memory peak is lifetime since start. Per-device VM block accounting, not host physical SSD I/O; do not sum stacked/duplicate counters. Absent device rows are unavailable, not zero. Physical I/O latency/queue depth and engine heap unavailable.";
type Boundaries = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Deserialize)]
struct Capture {
    role: Option<String>,
    id: String,
    counters: Option<Counters>,
    unavailable: Option<String>,
}

#[derive(Deserialize)]
struct Counters {
    captured_ns: u64,
    #[serde(rename = "cpu.stat")]
    cpu: String,
    #[serde(rename = "io.stat")]
    io: String,
    #[serde(rename = "memory.current")]
    memory: String,
    #[serde(rename = "memory.peak")]
    peak: String,
    state_logical_bytes: u64,
    state_allocated_bytes: u64,
}

struct Sample<'a> {
    id: &'a str,
    timestamp: u64,
    cpu_usec: u64,
    io: BTreeMap<&'a str, [u64; 4]>,
    memory: u64,
    peak: u64,
    logical: u64,
    allocated: u64,
}

fn unsigned(text: &str) -> io::Result<u64> {
    text.trim()
        .parse()
        .map_err(|_| invalid("Invalid unsigned cgroup counter"))
}

fn cpu_usage(text: &str) -> io::Result<u64> {
    let mut usage = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(value), None) = (fields.next(), fields.next(), fields.next()) else {
            return Err(invalid("Malformed cpu.stat row"));
        };
        let value = unsigned(value)?;
        if name == "usage_usec" && usage.replace(value).is_some() {
            return Err(invalid("Duplicate cpu.stat usage_usec"));
        }
    }
    usage.ok_or_else(|| invalid("Missing cpu.stat usage_usec"))
}

fn io_devices(text: &str) -> io::Result<BTreeMap<&str, [u64; 4]>> {
    let mut devices = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let device = fields.next().ok_or_else(|| invalid("Missing I/O device"))?;
        let (major, minor) = device
            .split_once(':')
            .ok_or_else(|| invalid("Invalid I/O device number"))?;
        unsigned(major)?;
        unsigned(minor)?;
        let mut counters = BTreeMap::new();
        for field in fields {
            let (name, value) = field
                .split_once('=')
                .ok_or_else(|| invalid("Malformed io.stat field"))?;
            if counters.insert(name, unsigned(value)?).is_some() {
                return Err(invalid("Duplicate io.stat counter"));
            }
        }
        // Linux can emit a bare device number for an all-zero row.
        let mut values = [0; 4];
        if !counters.is_empty() {
            for (index, name) in IO_FIELDS.into_iter().enumerate() {
                values[index] = *counters
                    .get(name)
                    .ok_or_else(|| invalid("Incomplete io.stat device row"))?;
            }
        }
        if devices.insert(device, values).is_some() {
            return Err(invalid("Duplicate io.stat device"));
        }
    }
    Ok(devices)
}

fn samples(captures: &[Capture]) -> io::Result<BTreeMap<&str, Vec<Sample<'_>>>> {
    let mut roles: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for capture in captures {
        if capture.counters.is_some() == capture.unavailable.is_some() {
            return Err(invalid(
                "Capture requires counters or an unavailable reason",
            ));
        }
        let Some(role) = capture.role.as_deref() else {
            if capture.counters.is_some() {
                return Err(invalid("Capture with counters requires a role"));
            }
            continue;
        };
        let samples = roles.entry(role).or_default();
        if let Some(c) = &capture.counters {
            samples.push(Sample {
                id: &capture.id,
                timestamp: c.captured_ns,
                cpu_usec: cpu_usage(&c.cpu)?,
                io: io_devices(&c.io)?,
                memory: unsigned(&c.memory)?,
                peak: unsigned(&c.peak)?,
                logical: c.state_logical_bytes,
                allocated: c.state_allocated_bytes,
            });
        }
    }
    Ok(roles)
}

#[derive(Default)]
struct IoTotals {
    seconds: f64,
    counts: [u128; 4],
}

impl IoTotals {
    fn report(&self) -> io::Result<Value> {
        let mut result = serde_json::Map::new();
        result.insert("observed_seconds".into(), json!(self.seconds));
        for (name, count) in IO_FIELDS.into_iter().zip(self.counts) {
            let count = u64::try_from(count).map_err(|_| invalid("I/O counter total overflow"))?;
            result.insert(name.into(), json!(count));
            result.insert(
                format!("{name}_per_second"),
                json!(count as f64 / self.seconds),
            );
        }
        Ok(Value::Object(result))
    }
}

fn memory_profile(samples: &[&Sample<'_>]) -> Option<[Value; 3]> {
    let min = samples.iter().map(|s| s.memory).min()?;
    let max = samples.iter().map(|s| s.memory).max()?;
    let count = samples.len() as u128;
    let total: u128 = samples.iter().map(|s| u128::from(s.memory)).sum();
    let average = if total.is_multiple_of(count) {
        json!((total / count) as u64)
    } else {
        json!(total as f64 / count as f64)
    };
    Some([json!(min), average, json!(max)])
}

fn span(samples: &[&Sample<'_>], value: impl Fn(&Sample<'_>) -> u64) -> Option<[u64; 3]> {
    let first = value(samples.first()?);
    let last = value(samples.last()?);
    let peak = samples.iter().map(|sample| value(sample)).max()?;
    Some([first, peak, last])
}

fn role_summary(samples: &[&Sample<'_>]) -> io::Result<Value> {
    let (mut cpu_seconds, mut cpu_ns, mut gaps) = (0.0, 0_u128, 0_u64);
    let mut io = BTreeMap::<_, IoTotals>::new();
    for interval in samples.windows(2) {
        let (before, after) = (interval[0], interval[1]);
        let elapsed = after.timestamp.saturating_sub(before.timestamp);
        let Some(cpu) = after
            .cpu_usec
            .checked_sub(before.cpu_usec)
            .filter(|_| elapsed > 0 && before.id == after.id)
        else {
            gaps += 1;
            continue;
        };
        cpu_seconds += cpu as f64 / 1e6;
        cpu_ns += u128::from(elapsed);
        for (&device, new) in &after.io {
            let Some(old) = before.io.get(device) else {
                continue;
            };
            if new.iter().zip(old).any(|(end, start)| end < start) {
                gaps += 1;
                continue;
            }
            let total = io.entry(device).or_default();
            total.seconds += elapsed as f64 / 1e9;
            for (index, count) in total.counts.iter_mut().enumerate() {
                *count += u128::from(new[index] - old[index]);
            }
        }
    }
    let devices = io
        .into_iter()
        .map(|(device, total)| Ok((device, total.report()?)))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    Ok(json!({
        "samples": samples.len(),
        "observed_cpu_core_seconds": cpu_seconds,
        "average_cpu_percent_one_core_100": (cpu_ns > 0)
            .then(|| cpu_seconds / (cpu_ns as f64 / 1e9) * 100.0),
        "sampled_memory_bytes_min_mean_max": memory_profile(samples),
        "native_peak_memory_bytes": samples.iter().map(|sample| sample.peak).max(),
        "state_disk_bytes_baseline_peak_settled": if samples.is_empty() {
            json!({})
        } else {
            json!({"state_logical_bytes": span(samples, |s| s.logical),
                   "state_allocated_bytes": span(samples, |s| s.allocated)})
        },
        "native_block_io": (!devices.is_empty()).then_some(devices),
        "counter_reset_or_identity_gaps": gaps,
        "scope": SCOPE,
    }))
}

fn reduce(captures: &[Capture], boundaries: &Boundaries) -> io::Result<(Value, Value)> {
    let roles = samples(captures)?;
    let totals = roles
        .iter()
        .map(|(&role, readings)| {
            let selected: Vec<_> = readings.iter().collect();
            Ok((role, role_summary(&selected)?))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let mut phases = BTreeMap::new();
    for (case, boundaries) in boundaries {
        let mut ordered: Vec<_> = boundaries.iter().collect();
        ordered.sort_by_key(|(_, timestamp)| **timestamp);
        let mut report = BTreeMap::new();
        for pair in ordered.windows(2) {
            let ((name, &start), (_, &end)) = (pair[0], pair[1]);
            if start == end {
                return Err(invalid("Duplicate resource phase timestamps"));
            }
            let mut members = BTreeMap::new();
            for (&role, samples) in &roles {
                let selected: Vec<_> = samples
                    .iter()
                    .filter(|s| (start..=end).contains(&s.timestamp))
                    .collect();
                if !selected.is_empty() {
                    members.insert(role, role_summary(&selected)?);
                }
            }
            report.insert(
                name,
                json!({"started_ns": start, "ended_ns": end, "roles": members}),
            );
        }
        phases.insert(case, report);
    }
    Ok((json!(totals), json!(phases)))
}

pub(super) fn from_run(run: &Path, boundaries: &Boundaries) -> io::Result<Value> {
    let path = run.join("resources.jsonl");
    let bytes = required_bytes(&path)?;
    let (roles, phases) = reduce(&read_rows(&bytes, &path)?, boundaries)?;
    Ok(json!({"roles": roles, "phases": phases, "raw_sha256": hex_digest(&bytes)}))
}

pub(super) fn sha256(value: &str) -> bool {
    value.len() == 64 && lower_hex(value)
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Deserialize)]
struct Evidence {
    raw_sha256: String,
    phase_boundaries: Boundaries,
}

pub(super) fn verify_saved(run: &Path, totals: &Value, phases: &Value) -> io::Result<()> {
    let evidence: Evidence = required(&run.join("resource-evidence.json"))?;
    if !evidence.phase_boundaries.is_empty() {
        let cohort = run
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| invalid("Expected run inside its evidence cohort"))?;
        let cases = cohort.join("cases");
        require_dir(&cases)?;
        for (id, boundaries) in &evidence.phase_boundaries {
            if id.len() != 32 || !lower_hex(id) {
                return Err(invalid("Invalid resource phase case ID"));
            }
            let case = cases.join(id);
            require_dir(&case)?;
            let result: Value = required(&case.join("result.json"))?;
            if result["phase_boundaries_ns"] != json!(boundaries) {
                return Err(invalid("Saved case resource phase bounds changed"));
            }
        }
    }
    let current = from_run(run, &evidence.phase_boundaries)?;
    if current["raw_sha256"] != evidence.raw_sha256
        || current["roles"] != *totals
        || current["phases"] != *phases
    {
        return Err(invalid(
            "Saved cgroup evidence or resource summaries changed",
        ));
    }
    Ok(())
}

pub(super) fn cli(root: &Path, run: &Path) -> io::Result<()> {
    let run = owned_directory(root, run, "results")?;
    let mut input = Vec::new();
    io::stdin().take(LIMIT + 1).read_to_end(&mut input)?;
    if input.len() as u64 > LIMIT {
        return Err(invalid("Oversized resource phase request"));
    }
    let boundaries = serde_json::from_slice(&input).map_err(io::Error::other)?;
    let report = from_run(&run, &boundaries)?;
    serde_json::to_writer(io::stdout().lock(), &report).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, timestamp: u64, cpu: u64, io: &str) -> Capture {
        Capture {
            id: id.into(),
            role: Some("source".into()),
            unavailable: None,
            counters: Some(Counters {
                captured_ns: timestamp,
                cpu: format!("usage_usec {cpu}\n"),
                io: io.into(),
                memory: "100".into(),
                peak: "200".into(),
                state_logical_bytes: 1000,
                state_allocated_bytes: 4096,
            }),
        }
    }

    #[test]
    fn cpu_io_and_inclusive_phase_windows_share_the_same_samples() -> io::Result<()> {
        let readings = [
            sample("one", 1_000_000_000, 1000, "254:0\n"),
            sample(
                "one",
                3_000_000_000,
                1_001_000,
                "254:0 rbytes=400 wbytes=1000 rios=4 wios=10\n",
            ),
            sample("two", 4_000_000_000, 0, ""),
        ];
        let boundaries = BTreeMap::from([(
            "case".into(),
            BTreeMap::from([
                ("degraded".into(), 1_000_000_000),
                ("healed".into(), 3_000_000_000),
            ]),
        )]);
        let (totals, phases) = reduce(&readings, &boundaries)?;
        let value = &totals["source"];
        let device = &value["native_block_io"]["254:0"];
        assert_eq!(value["observed_cpu_core_seconds"], 1.0);
        assert_eq!(value["average_cpu_percent_one_core_100"], 50.0);
        assert_eq!(value["counter_reset_or_identity_gaps"], 1);
        assert_eq!(
            value["sampled_memory_bytes_min_mean_max"],
            json!([100, 100, 100])
        );
        assert_eq!(
            value["state_disk_bytes_baseline_peak_settled"]["state_allocated_bytes"],
            json!([4096, 4096, 4096])
        );
        assert_eq!(device["rbytes"], 400);
        assert_eq!(device["wios_per_second"], 5.0);
        assert_eq!(phases["case"]["degraded"]["roles"]["source"]["samples"], 2);
        Ok(())
    }

    #[test]
    fn resets_and_unobserved_devices_do_not_become_zero_io_rates() -> io::Result<()> {
        let readings = [
            sample("one", 1, 1000, "254:0\n"),
            sample("one", 2, 1, ""),
            sample("one", 3, 2, "254:0\n"),
        ];
        let (totals, _) = reduce(&readings, &Boundaries::new())?;
        let value = &totals["source"];
        assert_eq!(value["counter_reset_or_identity_gaps"], 1);
        assert!(value["native_block_io"].is_null());
        Ok(())
    }

    #[test]
    fn incomplete_negative_or_duplicated_native_fields_are_rejected() {
        for row in [
            "254:0 rbytes=1",
            "254:0 rbytes=-1 wbytes=0 rios=0 wios=0",
            "254:0 rbytes=1 rbytes=2 wbytes=0 rios=0 wios=0",
            "254:0\n254:0",
        ] {
            assert!(io_devices(row).is_err(), "{row}");
        }
        assert!(cpu_usage("usage_usec 1\nusage_usec 2").is_err());
    }

    #[test]
    fn saved_resource_proof_rejects_changed_raw_stream_bounds_or_totals() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let run = temp.path().join("runs/run");
        let id = "0123456789abcdef0123456789abcdef";
        let case = temp.path().join("cases").join(id);
        std::fs::create_dir_all(&run)?;
        std::fs::create_dir_all(&case)?;
        let bounds: Boundaries = BTreeMap::from([(
            id.into(),
            BTreeMap::from([("load".into(), 1), ("finish".into(), 2)]),
        )]);
        let raw = run.join("resources.jsonl");
        let body = br#"{"id":"one","unavailable":"cgroup disappeared"}"#;
        std::fs::write(&raw, body)?;
        let result = case.join("result.json");
        let case_body = json!({"phase_boundaries_ns": bounds[id]}).to_string();
        std::fs::write(&result, &case_body)?;
        let expected = from_run(&run, &bounds)?;
        let (totals, phases) = (&expected["roles"], &expected["phases"]);
        std::fs::write(
            run.join("resource-evidence.json"),
            json!({"raw_sha256": expected["raw_sha256"], "phase_boundaries": bounds}).to_string(),
        )?;
        verify_saved(&run, totals, phases)?;
        assert!(verify_saved(&run, &json!({"fabricated": 1}), phases).is_err());
        std::fs::write(&result, "{}")?;
        assert!(verify_saved(&run, totals, phases).is_err());
        std::fs::write(&result, case_body)?;
        std::fs::write(&raw, [body.as_slice(), b"\n"].concat())?;
        assert!(verify_saved(&run, totals, phases).is_err());
        Ok(())
    }
}
