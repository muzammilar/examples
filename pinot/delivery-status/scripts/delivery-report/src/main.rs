mod history;

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn exists(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            } =>
        {
            Ok(true)
        }
        Ok(_) => Err(format!("unexpected evidence path type: {}", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn entries(path: &Path, include: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>> {
    if !exists(path, true)? {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    for entry in path.read_dir()? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(&include) {
            matches.push(entry.path());
        }
    }
    matches.sort_unstable();
    Ok(matches)
}

fn directories(path: &Path) -> Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for path in entries(path, |name| !name.starts_with('.'))? {
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_symlink() {
            return Err(format!("linked case directory: {}", path.display()).into());
        }
        if kind.is_dir() {
            directories.push(path);
        }
    }
    Ok(directories)
}

fn name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| "invalid evidence file name".into())
}

fn file(path: &Path) -> Result<File> {
    if !exists(path, false)? {
        return Err(format!("missing evidence: {}", path.display()).into());
    }
    Ok(File::open(path)?)
}

fn load(path: &Path) -> Result<Value> {
    serde_json::from_reader(BufReader::new(file(path)?))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

fn matching_json(path: &Path, prefix: &str) -> Result<Vec<PathBuf>> {
    entries(path, |entry| {
        entry.starts_with(prefix) && entry.ends_with(".json")
    })
}

fn disk_usage(path: &Path) -> Result<Value> {
    let mut by_role = BTreeMap::new();
    for line in BufReader::new(file(path)?).lines() {
        let line = line?;
        let fields: Vec<_> = line.split_whitespace().take(4).collect();
        if let [_, role, kilobytes, _] = fields.as_slice()
            && *kilobytes != "unavailable"
        {
            let bytes = kilobytes
                .parse::<u64>()?
                .checked_mul(1024)
                .ok_or("disk counter overflow")?;
            let (min, max, last) = by_role
                .entry((*role).to_owned())
                .or_insert((bytes, bytes, bytes));
            *min = (*min).min(bytes);
            *max = (*max).max(bytes);
            *last = bytes;
        }
    }
    Ok(json!(
        by_role
            .into_iter()
            .map(|(role, (min, max, last))| { (role, json!({"min":min, "max":max, "last":last})) })
            .collect::<BTreeMap<_, _>>()
    ))
}

fn case_report(dir: &Path) -> Result<Option<Value>> {
    if !exists(dir, true)? || !exists(&dir.join("fixture.json"), false)? {
        return Ok(None);
    }
    let mut row = json!({"run": name(dir)?, "fixture": load(&dir.join("fixture.json"))?});
    for entry in [
        "case-status",
        "producer-done",
        "fault-state",
        "restarted-server-state",
        "initial-redundancy",
        "final-redundancy",
        "verified-during-outage",
    ] {
        let path = dir.join(format!("{entry}.json"));
        if exists(&path, false)? {
            row[entry] = load(&path)?;
        }
    }
    row["verifications"] = json!(
        matching_json(dir, "verify-")?
            .iter()
            .map(|path| load(path))
            .collect::<Result<Vec<_>>>()?
    );
    for (prefix, key) in [
        ("filtered-queries-", "filtered_queries_latest"),
        ("config-", "effective_config"),
    ] {
        if let Some(path) = matching_json(dir, prefix)?.last() {
            row[key] = load(path)?;
        }
    }
    let producer = dir.join("producer.jsonl");
    if exists(&producer, false)? {
        row.as_object_mut()
            .expect("case report is an object")
            .extend(history::producer(&producer)?);
    }
    row["final_cgroup_counters"] = json!(
        matching_json(dir, "cgroup-")?
            .iter()
            .map(|path| { Ok((name(path)?.trim_end_matches(".json"), load(path)?)) })
            .collect::<Result<BTreeMap<_, _>>>()?
    );
    let disk = dir.join("disk-samples.tsv");
    if exists(&disk, false)? {
        row["allocated_bytes_by_role_all_retained_tables"] = disk_usage(&disk)?;
    }
    let reader = dir.join("live-reader.jsonl");
    if exists(&reader, false)? {
        row["live_reader"] = history::reader(&reader)?;
    }
    Ok(Some(row))
}

fn resources(root: &Path, evidence: &Path, python: &OsStr) -> Result<Vec<Value>> {
    let mut by_command = HashMap::new();
    let mut observations = Vec::new();
    for raw in entries(evidence, |name| {
        name.starts_with("resources-") && name.ends_with(".jsonl")
    })? {
        file(&raw)?;
        let process = Command::new(python)
            .arg(root.join("scripts/resource_report.py"))
            .arg(&raw)
            .output()?;
        if !process.status.success() {
            return Err(format!(
                "resource replay {} failed: {}",
                raw.display(),
                String::from_utf8_lossy(&process.stderr).trim()
            )
            .into());
        }
        let mut report: Value = serde_json::from_slice(&process.stdout)?;
        let command: Vec<String> =
            serde_json::from_value(report["environment"]["command"].clone())?;
        let actors = report["actors"]
            .as_array_mut()
            .ok_or("missing resource actor array")?;
        for actor in actors {
            actor
                .as_object_mut()
                .ok_or("resource actor is not an object")?
                .remove("container_lifetime_counters_at_last_sample");
        }
        let observation = json!({
            "raw": name(&raw)?, "environment": report["environment"].take(),
            "sampled_aggregate_memory_peak_bytes": report["sampled_aggregate_memory_peak_bytes"].as_u64().ok_or("missing aggregate memory peak")?,
            "actors": report["actors"].take(), "limits": report["limits"].take(),
        });
        let position = *by_command.entry(command).or_insert(observations.len());
        if position == observations.len() {
            observations.push(observation);
        } else {
            observations[position] = observation;
        }
    }
    Ok(observations)
}

fn read_text(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut output = String::new();
    file(path)?.read_to_string(&mut output)?;
    Ok(output)
}

fn report(root: &Path, python: &OsStr) -> Result<PathBuf> {
    let evidence = root.join("results");
    if !exists(&evidence, true)? {
        return Err("missing results directory".into());
    }
    let build = root.join(".build");
    let build_receipts = evidence.join("builds");
    if !exists(&build, true)? || !exists(&build_receipts, true)? {
        return Err("missing build directories".into());
    }
    let target = evidence.join("current-report.json");
    exists(&target, false)?;
    let mut paths = directories(&evidence.join("cases"))?;
    for retired in directories(&evidence.join("retired"))? {
        paths.extend(directories(&retired.join("cases"))?);
    }
    paths.sort_unstable();
    let mut cases = Vec::new();
    for path in paths {
        cases.extend(case_report(&path)?);
    }
    let output = json!({
        "scope": "Level 3 local server failure and exact latest-state recovery. Diagnostic timings, no sustained cross-system winner.",
        "cases": cases,
        "resource_observations": resources(root, &evidence, python)?,
        "image_source_sha256": read_text(&build.join("image-source.sha256"))?,
        "filesystem_environment": read_text(&build_receipts.join("environment-storage.log"))?,
        "representative_native_segment_metadata": read_text(&build_receipts.join("segment-metadata.log"))?,
        "accounting_limits": [
            "Directory bytes include older versions, completed/consuming segments, indexes and all retained tables. Server copies, controller archives and Kafka logs are separate roles, not a codec ratio.",
            "The original producer summaries used a floor percentile; ACK journal timings above are independently recalculated with nearest rank. Raw summaries remain preserved.",
            "First/repeated filters use an already queried backend, not physical cold storage. Short diagnostics do not establish a performance winner.",
            "IOPS/device latency absent from Docker counters is unavailable, not zero.",
        ],
        "unrun": [
            "Kubernetes/Helm", "minimal single node", "Kafka or metadata quorum loss",
            "permanent disk replacement", "independent backup restore", "scale/rebalance/upgrades",
            "retention pressure", "matched competitor benchmark",
        ],
    });
    let mut staging = tempfile::NamedTempFile::new_in(&evidence)?;
    serde_json::to_writer_pretty(&mut staging, &output)?;
    staging.write_all(b"\n")?;
    staging.as_file().sync_all()?;
    staging.persist(&target)?;
    Ok(target)
}

fn main() -> Result<()> {
    let python = std::env::args_os()
        .nth(1)
        .ok_or("usage: pinot-delivery-report PYTHON")?;
    println!("{}", report(&std::env::current_dir()?, &python)?.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_only_generated_report_and_refuses_result_link() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let historical = root.join("reports/QUALIFICATION.json");
        for name in ["reports", ".build", "results/builds"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let original = b"{\"historical\":true}\n";
        fs::write(&historical, original).unwrap();
        fs::write(root.join(".build/image-source.sha256"), "fixture\n").unwrap();
        for name in ["environment-storage.log", "segment-metadata.log"] {
            fs::write(root.join("results/builds").join(name), "").unwrap();
        }
        let target = report(root, OsStr::new("unused")).unwrap();
        assert_eq!(load(&target).unwrap()["image_source_sha256"], "fixture\n");
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(&historical, &target).unwrap();
        assert!(report(root, OsStr::new("unused")).is_err());
        assert_eq!(fs::read(&historical).unwrap(), original);
    }

    #[test]
    fn archive_notes_are_ignored_and_linked_cases_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let cases = tmp.path();
        fs::write(cases.join("notes.txt"), "scratch notes").unwrap();
        fs::create_dir(cases.join("actual-case")).unwrap();
        assert_eq!(directories(cases).unwrap(), [cases.join("actual-case")]);
        std::os::unix::fs::symlink(cases.join("actual-case"), cases.join("linked-case")).unwrap();
        assert!(directories(cases).is_err());
    }
}
