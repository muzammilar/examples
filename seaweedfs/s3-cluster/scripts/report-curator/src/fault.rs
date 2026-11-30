//! Recover per-fault counts and durations from the saved reader/writer journals.
use super::{BodyReadback, ReplicaBytes, field, invalid, read, regular};
use chrono::DateTime;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader},
    path::Path,
};

fn records<T: DeserializeOwned>(
    path: &Path,
    mut observe: impl FnMut(T) -> io::Result<()>,
) -> io::Result<()> {
    if regular(path)?.is_none() {
        return Ok(());
    }
    let mut input = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            return Err(invalid(format!(
                "Incomplete durable journal: {}",
                path.display()
            )));
        }
        observe(
            serde_json::from_slice(&line)
                .map_err(|error| invalid(format!("{}: {error}", path.display())))?,
        )?;
    }
}

#[derive(Deserialize)]
struct Mark {
    phase: String,
    time: f64,
}

#[derive(Deserialize)]
struct Operation {
    stage: String,
    time: Option<f64>,
}

impl Operation {
    fn timestamp(&self) -> io::Result<f64> {
        self.time
            .ok_or_else(|| invalid(format!("Missing time for {} observation", self.stage)))
    }
}

#[derive(Deserialize)]
struct ContainerObservation {
    #[serde(rename = "State")]
    state: ExitState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExitState {
    running: bool,
    exit_code: i32,
    finished_at: String,
    #[serde(rename = "OOMKilled")]
    oom_killed: bool,
}

fn docker_timestamp(stamp: &str) -> io::Result<f64> {
    // Preserve datetime.fromisoformat(...).timestamp() for the saved Docker
    // nanosecond text followed by Python's microsecond timestamp conversion.
    let parsed = DateTime::parse_from_rfc3339(stamp).map_err(io::Error::other)?;
    Ok(parsed.timestamp_micros() as f64 / 1_000_000.0)
}

pub(super) fn summarize(case: &Path, name: &str) -> io::Result<Value> {
    let ContainerObservation { state } = read(&case.join("stopped.json"))?;
    if state.running || state.exit_code != 137 || state.oom_killed {
        return Err(invalid(
            "Saved observation does not establish a SIGKILL exit",
        ));
    }
    let killed = docker_timestamp(&state.finished_at)?;
    let mut marks = BTreeMap::new();
    records(&case.join("phases.jsonl"), |mark: Mark| {
        marks.insert(mark.phase, mark.time);
        Ok(())
    })?;
    let mark = |phase: &str| {
        marks
            .get(phase)
            .copied()
            .ok_or_else(|| invalid(format!("Missing phase {phase}")))
    };
    let (injection, outage, repair, after) = (
        mark("injection")?,
        mark("outage")?,
        mark("repair")?,
        mark("after")?,
    );
    if !(injection <= killed && killed <= outage && outage <= repair && repair <= after) {
        return Err(invalid("Fault and workload clocks disagree"));
    }

    let (mut acks, mut ambiguous, mut outage_acks) = (0, 0, 0);
    let mut first_after: Option<f64> = None;
    records(&case.join("churn.jsonl"), |event: Operation| {
        match event.stage.as_str() {
            "ack" => {
                acks += 1;
                let time = event.timestamp()?;
                if time >= killed {
                    let delay = time - killed;
                    first_after = Some(first_after.map_or(delay, |previous| previous.min(delay)));
                    outage_acks += u64::from(time < repair);
                }
            }
            "ambiguous" => ambiguous += 1,
            _ => {}
        }
        Ok(())
    })?;
    let first_after =
        first_after.ok_or_else(|| invalid("No successful write after the proven crash"))?;

    let (mut gets, mut get_errors, mut outage_gets) = (0, 0, 0);
    records(&case.join("reader.jsonl"), |event: Operation| {
        match event.stage.as_str() {
            "get" => {
                gets += 1;
                let time = event.timestamp()?;
                outage_gets += u64::from(killed <= time && time < repair);
            }
            "get_error" => get_errors += 1,
            "wrong" => {
                return Err(invalid(
                    "Reader recorded incorrect data in a passing fault case",
                ));
            }
            _ => {}
        }
        Ok(())
    })?;
    if gets == 0 {
        return Err(invalid(
            "Passing fault case lacks a successful read witness",
        ));
    }

    let body: BodyReadback = read(&case.join("reconciliation.json"))?;
    body.validate()?;
    let physical: ReplicaBytes = read(&case.join("replica-byte-audit.json"))?;
    physical.validate()?;
    let result: Value = read(&case.join("result.json"))?;
    let mut summary = json!({
        "case": name,
        "mode": field(&result, "mode")?,
        "target": field(&result, "target")?,
        "ack_objects": acks,
        "ambiguous_puts": ambiguous,
        "successful_gets": gets,
        "get_errors": get_errors,
        "wrong_reads": 0,
        "outage_ack_objects": outage_acks,
        "outage_gets": outage_gets,
        "first_ack_after_proven_exit_seconds": first_after,
        "longest_read_completion_gap_seconds": field(&result, "longest_read_completion_gap_seconds")?,
        "restart_to_ready_seconds": field(&result, "ready_seconds")?,
        "exit_to_native_replica_barrier_seconds": after - killed,
        "survivors_unchanged": field(&result, "survivors_unchanged")?,
        "objects_verified": body.objects_verified,
        "direct_replica_chunk_reads": physical.direct_replica_chunk_reads,
        "phases": field(&result, "phases")?,
    });
    if let Some(multipart) = result.get("multipart") {
        summary["multipart"] = multipart.clone();
    }
    Ok(summary)
}
