//! Admission for native send streams and reader phase observations.
use crate::{FileIdentity, inspect_stamped_file};
use regex_lite::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
enum Request {
    Stream {
        exit_code: i64,
        stderr_present: bool,
        stdout: String,
        size: u64,
        expected_snapshots: Vec<String>,
    },
    ArchiveProof(ArchiveProof),
    ReadSummary {
        records: Vec<Value>,
    },
    Fio {
        report: Value,
        direction: IoDirection,
        exact_bytes: Option<u64>,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum IoDirection {
    Read,
    Write,
    Mixed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveProof {
    path: PathBuf,
    identity: FileIdentity,
    node: String,
    exit_code: i64,
    stderr_present: bool,
    stdout: String,
    expected_snapshots: Vec<String>,
}

fn archive_proof(request: ArchiveProof) -> io::Result<Value> {
    let root = request
        .path
        .parent()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("missing pool archive identity"))?;
    if !matches!(request.node.as_str(), "source" | "target")
        || request
            .path
            .file_name()
            .is_none_or(|name| name != "pool.zfs")
        || request
            .path
            .parent()
            .and_then(|path| path.parent())
            .and_then(|path| path.file_name())
            .is_none_or(|name| name != "pool-archives")
        || root.len() != 32
        || !root
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid("invalid pool archive identity"));
    }
    let suffix = format!("@evidence_{root}");
    let snapshot = format!("zfslab{suffix}");
    let expected: BTreeSet<_> = request.expected_snapshots.iter().collect();
    if !expected.contains(&snapshot)
        || expected.len() != request.expected_snapshots.len()
        || !expected.iter().all(|name| {
            name.strip_suffix(&suffix)
                .is_some_and(|dataset| dataset == "zfslab" || dataset.starts_with("zfslab/"))
        })
    {
        return Err(invalid("invalid recursive snapshot inventory"));
    }
    if !stream_complete(
        request.exit_code,
        request.stderr_present,
        &request.stdout,
        request.identity.2,
        &request.expected_snapshots,
    ) {
        return Ok(Value::Null);
    }
    if fs::canonicalize(&request.path)? != request.path {
        return Err(invalid("pool archive must have real ancestry"));
    }
    let body = inspect_stamped_file(&request.path, Some(request.identity))?;
    if fs::canonicalize(&request.path)? != request.path {
        return Err(invalid("pool archive ancestry changed during hashing"));
    }
    Ok(json!({
        "node": request.node,
        "snapshot": snapshot,
        "dataset_snapshots": request.expected_snapshots,
        "archive": request.path,
        "bytes": body.bytes,
        "sha256": body.sha256,
        "native_stream_check_exit_code": request.exit_code,
        "native_stream_summary": request.stdout,
        "scope": "Native recursive send stream preserved outside both guests before reset; no restore qualification claimed.",
    }))
}

fn invalid(message: &str) -> io::Error {
    io::Error::other(message)
}

fn stream_complete(code: i64, stderr: bool, output: &str, size: u64, expected: &[String]) -> bool {
    if code != 0
        || output.contains('\0')
        || stderr
        || output.contains("Expected checksum differs")
        || output.contains("Incorrect checksum")
    {
        return false;
    }
    let counter = |label: &str| -> Option<u64> {
        let pattern = Regex::new(&format!(r"(?m)^\s*{label} = ([0-9]+)(?:\s|$)")).unwrap();
        let mut found = pattern.captures_iter(output);
        let result = found.next()?.get(1)?.as_str().parse().ok()?;
        found.next().is_none().then_some(result)
    };
    let (Some(begin), Some(end), Some(length)) = (
        counter("Total DRR_BEGIN records"),
        counter("Total DRR_END records"),
        counter("Total stream length"),
    ) else {
        return false;
    };
    let headers = Regex::new(r"(?m)^\s*hdrtype = ([0-9]+)(?:\s|$)").unwrap();
    let mut count = 0_u64;
    let mut compounds = 0_u64;
    for header in headers.captures_iter(output) {
        match &header[1] {
            "1" => {}
            "2" => compounds += 1,
            _ => return false,
        }
        count += 1;
    }
    let names = Regex::new(r"(?m)^\s*toname = ([^\s]+)").unwrap();
    let names: BTreeSet<_> = names
        .captures_iter(output)
        .map(|m| m[1].to_owned())
        .collect();
    begin > 0
        && count == begin
        && begin.checked_add(compounds) == Some(end)
        && length == size
        && expected.iter().all(|name| names.contains(name))
}

#[derive(Default)]
struct Phase {
    elapsed_ns: Vec<u64>,
    failures: u64,
    mismatches: u64,
}

fn read_summary(records: &[Value]) -> io::Result<Value> {
    let mut phases = BTreeMap::<String, Phase>::new();
    for record in records {
        let object = record
            .as_object()
            .ok_or_else(|| invalid("Expected reader record object"))?;
        let text = |name| {
            object
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Missing reader phase/result"))
        };
        let start = text("phase_start")?;
        let end = text("phase_end")?;
        let phase = phases.entry(start.to_owned()).or_default();
        if start != end {
            continue;
        }
        match text("result")? {
            "ok" => phase.elapsed_ns.push(
                object
                    .get("elapsed_ns")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid("Expected exact nonnegative elapsed_ns"))?,
            ),
            "fail" => phase.failures += 1,
            "mismatch" => phase.mismatches += 1,
            _ => return Err(invalid("Unknown reader result")),
        }
    }
    let mut output = serde_json::Map::new();
    for (name, mut phase) in phases {
        phase.elapsed_ns.sort_unstable();
        output.insert(
            name,
            json!({"ok":phase.elapsed_ns.len(), "fail":phase.failures,
            "mismatch":phase.mismatches, "elapsed_ns":phase.elapsed_ns}),
        );
    }
    Ok(Value::Object(output))
}

fn check_fio(report: &Value, direction: IoDirection, expected: Option<u64>) -> io::Result<()> {
    let jobs = report["jobs"]
        .as_array()
        .filter(|jobs| !jobs.is_empty())
        .ok_or_else(|| invalid("fio failed: no jobs in native output"))?;
    let keys = match direction {
        IoDirection::Read => &["read"][..],
        IoDirection::Write => &["write"][..],
        IoDirection::Mixed => &["read", "write"][..],
    };
    let total = jobs.iter().try_fold(0u64, |total, job| {
        if job["error"].as_u64() != Some(0) {
            return Err(invalid("fio failed: invalid or nonzero job status"));
        }
        keys.iter().try_fold(total, |total, &direction| {
            let bytes = job[direction]["io_bytes"]
                .as_u64()
                .ok_or_else(|| invalid("fio failed: invalid native byte count"))?;
            total
                .checked_add(bytes)
                .ok_or_else(|| invalid("fio failed: native byte total overflow"))
        })
    })?;
    match (direction, expected) {
        (IoDirection::Mixed, None) if total > 0 => Ok(()),
        (IoDirection::Mixed, None) => Err(invalid("fio did not record any timed I/O")),
        (IoDirection::Read | IoDirection::Write, Some(bytes)) if bytes > 0 && total == bytes => {
            Ok(())
        }
        _ => Err(invalid(
            "fio did not process the complete expected byte range",
        )),
    }
}

pub fn run(mut input: impl Read, output: &mut impl Write) -> io::Result<()> {
    let mut bytes = Vec::new();
    input.by_ref().take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Evidence request exceeds 8 MiB"));
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let result = match request {
        Request::Stream {
            exit_code,
            stderr_present,
            stdout,
            size,
            expected_snapshots,
        } => json!(stream_complete(
            exit_code,
            stderr_present,
            &stdout,
            size,
            &expected_snapshots
        )),
        Request::ArchiveProof(request) => archive_proof(request)?,
        Request::ReadSummary { records } => read_summary(&records)?,
        Request::Fio {
            report,
            direction,
            exact_bytes,
        } => {
            json!(
                check_fio(&report, direction, exact_bytes)
                    .err()
                    .map(|error| error.to_string())
            )
        }
    };
    serde_json::to_writer(&mut *output, &result).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compound_packages_require_extra_end_and_exact_snapshot_inventory() {
        let good = "hdrtype = 2\nhdrtype = 1\ntoname = zfslab@proof\nTotal DRR_BEGIN records = 2\nTotal DRR_END records = 3\nTotal stream length = 1024\n";
        assert!(stream_complete(
            0,
            false,
            good,
            1024,
            &["zfslab@proof".into()]
        ));
        for bad in [
            good.replace("END records = 3", "END records = 2"),
            format!("{good}Total DRR_END records = 3\n"),
            format!("{good}Incorrect checksum"),
        ] {
            assert!(!stream_complete(0, false, &bad, 1024, &[]));
        }
        assert!(!stream_complete(
            0,
            false,
            good,
            1024,
            &["zfslab/data@proof".into()]
        ));
        assert!(!stream_complete(0, true, good, 1024, &[]));
    }
    #[test]
    fn phase_crossings_do_not_hide_failures_or_round_integer_durations() {
        let records = json!([
            {"kind":"read","phase_start":"baseline","phase_end":"baseline","result":"ok","elapsed_ns":9007199254740993_u64},
            {"kind":"read","phase_start":"fault","phase_end":"recovery","result":"ok","elapsed_ns":1},
            {"kind":"read","phase_start":"baseline","phase_end":"baseline","result":"mismatch"},
            {"kind":"read","phase_start":"baseline","phase_end":"baseline","result":"fail"}
        ]);
        let result = read_summary(records.as_array().unwrap()).unwrap();
        assert_eq!(result["baseline"]["elapsed_ns"][0], 9007199254740993_u64);
        assert_eq!(result["baseline"]["fail"], 1);
        assert_eq!(result["baseline"]["mismatch"], 1);
        assert_eq!(result["fault"]["ok"], 0);
        let mut bad = records.clone();
        bad[0]["elapsed_ns"] = json!(9007199254740992.0);
        assert!(read_summary(bad.as_array().unwrap()).is_err());
    }
    #[test]
    fn incomplete_or_oversized_requests_never_emit_success() {
        for bytes in [b"{".to_vec(), vec![b' '; LIMIT as usize + 1]] {
            let mut output = Vec::new();
            assert!(run(bytes.as_slice(), &mut output).is_err());
            assert!(output.is_empty());
        }
    }
}
