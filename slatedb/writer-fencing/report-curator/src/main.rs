use serde_json::{Map, Value, json};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

type Result<T> = io::Result<T>;

fn filename(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid(path, "expected a UTF-8 file name"))
}

fn invalid(path: &Path, problem: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!("{}: {problem}", path.display()),
    )
}

fn optional_file(path: &Path) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(value) if value.is_file() => File::open(path).map(Some),
        Ok(_) => Err(invalid(path, "expected a regular evidence file")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn directory_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(value) if value.is_dir() => Ok(true),
        Ok(_) => Err(invalid(path, "expected a real evidence directory")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !directory_exists(path)? {
        return Ok(Vec::new());
    }
    let mut paths = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort_unstable();
    Ok(paths)
}

fn case_directories(path: &Path) -> Result<Vec<PathBuf>> {
    entries(path)?
        .into_iter()
        .filter_map(|child| match fs::symlink_metadata(&child) {
            Ok(value) if value.is_dir() => Some(Ok(child)),
            Ok(value) if value.is_file() => None,
            Ok(_) => Some(Err(invalid(&child, "expected a real case directory"))),
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn optional_text(path: &Path) -> Result<Option<String>> {
    optional_file(path)?
        .map(|mut file| {
            let mut body = String::new();
            file.read_to_string(&mut body)?;
            Ok(body.replace("\r\n", "\n").replace('\r', "\n"))
        })
        .transpose()
}

fn required_text(path: &Path) -> Result<String> {
    optional_text(path)?.ok_or_else(|| invalid(path, "missing evidence"))
}

fn optional_json(path: &Path) -> Result<Option<Value>> {
    optional_file(path)?
        .map(|file| serde_json::from_reader(BufReader::new(file)).map_err(|e| invalid(path, e)))
        .transpose()
}

fn required_json(path: &Path) -> Result<Value> {
    optional_json(path)?.ok_or_else(|| invalid(path, "missing evidence"))
}

const CASE_SOURCE: &str = concat!(
    "Native source CLI output from this case's preflight verifier, sealed before writer/reader actors. ",
    "This records the preflight image, not an inferred identity for every actor or later verification. ",
    "No fallback to mutable build output or historical aggregate artifacts.",
);

fn source_manifest(path: &Path, scope: &str) -> Result<Value> {
    let Some(body) = optional_text(path)? else {
        return Ok(json!({
            "available": false,
            "unavailable": format!("Missing {}", filename(path)?),
            "scope": scope,
        }));
    };
    let problem = if body.is_empty() || !body.ends_with('\n') {
        Some("Incomplete source manifest")
    } else if !body.lines().all(|line| {
        line.split_once("  ").is_some_and(|(digest, name)| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && !name.is_empty()
        })
    }) {
        Some("Invalid source manifest")
    } else {
        None
    };
    Ok(match problem {
        Some(unavailable) => {
            json!({"available": false, "unavailable": unavailable, "scope": scope})
        }
        None => json!({"available": true, "manifest": body, "scope": scope}),
    })
}

fn disk_usage(path: &Path) -> Result<Option<Value>> {
    let Some(source) = optional_file(path)? else {
        return Ok(None);
    };
    let (mut min, mut max, mut last) = (u64::MAX, 0, None);
    for (index, line) in BufReader::new(source).lines().enumerate() {
        let bytes = line?
            .split_whitespace()
            .nth(1)
            .and_then(|word| word.parse::<u64>().ok())
            .and_then(|kib| kib.checked_mul(1024))
            .ok_or_else(|| invalid(path, format!("invalid disk sample line {}", index + 1)))?;
        min = min.min(bytes);
        max = max.max(bytes);
        last = Some(bytes);
    }
    Ok(last.map(|last| json!({"min": min, "max": max, "last": last})))
}

fn live_reader(case: &Path) -> Result<Option<Value>> {
    let path = case.join("live-reader.jsonl");
    let Some(source) = optional_file(&path)? else {
        return Ok(None);
    };
    let (mut samples, mut visible, mut first_successor) = (0_u64, 0_u64, None);
    for line in BufReader::new(source).lines() {
        let row: Value = serde_json::from_str(&line?).map_err(|error| invalid(&path, error))?;
        let observed = row["visible"]
            .as_bool()
            .ok_or_else(|| invalid(&path, "reader observation lacks a boolean visibility"))?;
        samples += 1;
        visible += u64::from(observed);
        if observed {
            let key = row["key"]
                .as_str()
                .ok_or_else(|| invalid(&path, "visible observation lacks a key"))?;
            if first_successor.is_none() && key.starts_with("data/b/") {
                first_successor = Some(
                    row["at_ns"]
                        .as_u64()
                        .ok_or_else(|| invalid(&path, "first successor lacks a timestamp"))?,
                );
            }
        }
    }
    let mut report = json!({
        "samples": samples,
        "visible": visible,
        "temporarily_missing": samples - visible,
    });
    if let Some(at_ns) = first_successor {
        let path = case.join("opened-b.json");
        let opened = required_json(&path)?["opened_at_ns"]
            .as_u64()
            .ok_or_else(|| invalid(&path, "successor open timestamp missing"))?;
        let delta = i128::from(at_ns) - i128::from(opened);
        report["first_successor_visibility_after_open_ms"] = json!(delta as f64 / 1e6);
    }
    Ok(Some(report))
}

fn case_report(path: &Path) -> Result<Option<Value>> {
    let Some(fixture) = optional_json(&path.join("fixture.json"))? else {
        return Ok(None);
    };
    let mut source = source_manifest(&path.join("image-source.sha256"), CASE_SOURCE)?;
    if let Some(image) = optional_json(&path.join("source-image.json"))? {
        source["source_container"] = image;
    }
    let mut row = json!({
        "run": filename(path)?,
        "fixture": fixture,
        "source_provenance": source,
    });
    for name in [
        "case-status",
        "done-a",
        "done-b",
        "fenced-a",
        "object-stats",
    ] {
        if let Some(artifact) = optional_json(&path.join(format!("{name}.json")))? {
            row[name] = artifact;
        }
    }
    let contract = path.join("storage-contract.json");
    if let Some(mut storage) = optional_json(&contract)? {
        storage
            .as_object_mut()
            .ok_or_else(|| invalid(&contract, "storage contract must be an object"))?
            .remove("trials");
        row["storage_contract"] = storage;
    }
    let mut captures = Map::new();
    for evidence in entries(path)? {
        let name = filename(&evidence)?;
        if let Some(stem) = name.strip_suffix(".json")
            && stem.starts_with("cgroup-")
        {
            captures.insert(stem.into(), required_json(&evidence)?);
        }
    }
    row["final_cgroup_counters"] = Value::Object(captures);
    if let Some(usage) = disk_usage(&path.join("disk-samples.tsv"))? {
        row["whole_backend_allocated_bytes"] = usage;
    }
    if let Some(samples) = live_reader(path)? {
        row["live_reader"] = samples;
    }
    Ok(Some(row))
}

fn resource_report(root: &Path, python: &OsStr, raw: &Path) -> Result<Value> {
    // The shared observer owns Docker counter semantics for every example using it.
    drop(optional_file(raw)?.ok_or_else(|| invalid(raw, "missing resource samples"))?);
    let output = Command::new(python)
        .arg(root.join("scripts/resource_report.py"))
        .arg(raw)
        .output()?;
    if !output.status.success() {
        return Err(invalid(
            raw,
            format!(
                "resource analyzer exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim(),
            ),
        ));
    }
    let mut report: Map<String, Value> =
        serde_json::from_slice(&output.stdout).map_err(|e| invalid(raw, e))?;
    let actors = report
        .get_mut("actors")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid(raw, "resource analyzer lacks actor list"))?;
    for actor in actors {
        actor
            .as_object_mut()
            .ok_or_else(|| invalid(raw, "resource actor must be an object"))?
            .remove("container_lifetime_counters_at_last_sample");
    }
    let mut result = Map::from_iter([("raw".into(), json!(filename(raw)?))]);
    for key in [
        "environment",
        "sampled_aggregate_memory_peak_bytes",
        "actors",
        "limits",
    ] {
        let value = report
            .remove(key)
            .ok_or_else(|| invalid(raw, format!("resource analyzer lacks {key}")))?;
        result.insert(key.into(), value);
    }
    Ok(Value::Object(result))
}

fn curate(root: &Path, python: &OsStr) -> Result<Value> {
    let evidence = root.join("results");
    let raw_entries = entries(&evidence)?;
    for path in [
        evidence.join("builds"),
        root.join("reports"),
        root.join(".build"),
    ] {
        directory_exists(&path)?;
    }
    let mut paths = case_directories(&evidence.join("cases"))?;
    for archive in case_directories(&evidence.join("retired"))? {
        paths.extend(case_directories(&archive.join("cases"))?);
    }
    let mut cases = Vec::new();
    for path in paths {
        cases.extend(case_report(&path)?);
    }

    let mut observations = Vec::new();
    for raw in raw_entries {
        let name = filename(&raw)?;
        if name.starts_with("resources-") && name.ends_with(".jsonl") {
            observations.push(resource_report(root, python, &raw)?);
        }
    }
    let native_version = evidence.join("builds/backend-version.log");
    let version = required_text(&native_version)?;
    let latest_source = root.join(".build/image-source.sha256");
    Ok(json!({
        "scope": "Level 3 local correctness and writer takeover; timings are diagnostics, not sustained comparative benchmarks",
        "cases": cases,
        "resource_observations": observations,
        "application_capture_scope": concat!(
            "Every cgroup filename is retained independently, including timestamped verification ",
            "invocations and historical fixed-name files. The historical workload did not capture ",
            "native full-verifier CPU/memory at all; missing historical captures are unavailable, ",
            "not reconstructed or relabeled as latest.",
        ),
        "native_backend_version": version.lines().next()
            .ok_or_else(|| invalid(&native_version, "backend version is empty"))?,
        "filesystem_environment": required_text(&evidence.join("builds/environment-storage.log"))?,
        "effective_filer_rules": required_json(&evidence.join("effective-filer-rules.log"))?,
        "historical_source_artifact": source_manifest(
            &root.join("reports/HISTORICAL_SOURCE.sha256"),
            concat!(
                "Copied byte-for-byte from the previously published aggregate report, checked ",
                "against its original build manifest. Preserved documentary artifact only: no ",
                "per-case image binding was recorded for historical cases, and none is inferred retroactively.",
            ),
        )?,
        "latest_build_check_source": source_manifest(
            &latest_source,
            concat!(
                "Mutable output of the most recent make check; may differ from the currently tagged ",
                "image. This build artifact is not attributed to retained trials. Use each case's ",
                "sealed source capture when available.",
            ),
        )?,
        "storage_accounting": concat!(
            "LZ4 enabled. Object bytes include WAL, SST, manifests, checkpoints and pending GC. ",
            "Allocated bytes cover the entire backend and every retained case. Neither is an isolated codec compression ratio.",
        ),
        "unrun": [
            "replicated object-store HA", "physical power loss", "independent restore", "Kubernetes",
            "sustained object-store outage", "interrupted compaction/GC", "fair competitor benchmark",
        ],
    }))
}

fn run() -> Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let [python] = args.as_slice() else {
        return Err(io::Error::other("usage: slatedb-fencing-report PYTHON"));
    };
    let report = curate(&env::current_dir()?, python)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report).map_err(io::Error::other)?;
    writeln!(stdout)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("slatedb-fencing-report: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
