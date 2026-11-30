//! Summarize offline S3 witness and replica-byte receipts without contacting storage.
mod fault;
mod metadata;
mod placement;
mod resources;
mod topology;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, Metadata},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
};

const MANIFESTS: [&str; 3] = [
    "manifest.json",
    "cases-manifest.json",
    "benchmark-manifest.json",
];

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn regular(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => Ok(Some(info)),
        Ok(_) => Err(invalid(format!(
            "Not a regular evidence file: {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    regular(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))?;
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| invalid(format!("Missing evidence field {key}")))
}

#[derive(Deserialize)]
struct BodyReadback {
    objects_verified: usize,
    missing_acknowledged_keys: u64,
    corrupt_objects: u64,
    stale_versions: u64,
    extra_or_duplicate_keys: u64,
}

impl BodyReadback {
    fn validate(&self) -> io::Result<()> {
        if self.missing_acknowledged_keys != 0
            || self.corrupt_objects != 0
            || self.stale_versions != 0
            || self.extra_or_duplicate_keys != 0
        {
            return Err(invalid("Failed body reconciliation"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ReplicaBytes {
    objects: usize,
    direct_replica_chunk_reads: u64,
    mismatched_objects: u64,
    non_owner_negative_control: bool,
}

impl ReplicaBytes {
    fn validate(&self) -> io::Result<()> {
        if self.mismatched_objects != 0 || !self.non_owner_negative_control {
            return Err(invalid("Failed physical-byte oracle"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Key {
    key: String,
}

#[derive(Deserialize)]
struct Attempt {
    object: Key,
    acked: bool,
}

#[derive(Deserialize)]
struct CaseStatus {
    passed: bool,
}

fn fault_cases(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut cases = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"fault-") {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Linked fault directory: {}",
                entry.path().display()
            )));
        }
        if kind.is_dir() {
            cases.push(entry.path());
        }
    }
    cases.sort();
    Ok(cases)
}

fn summarize(root: &Path) -> io::Result<Value> {
    let mut cases = Vec::new();
    let mut failed = Vec::new();
    let mut confirmed = BTreeSet::new();
    let history_path = root.join("fault-history.json");
    let history: Vec<Attempt> = read(&history_path)?;
    let attempts = history.len();
    let mut acknowledgments = 0;
    let mut required = BTreeSet::new();
    for attempt in history.into_iter().filter(|attempt| attempt.acked) {
        required.insert(attempt.object.key);
        acknowledgments += 1;
    }
    let history_time = fs::metadata(history_path)?.modified()?;
    let mut latest = history_time;
    for name in MANIFESTS.into_iter().chain(["benchmark-attempts.json"]) {
        let path = root.join(name);
        if let Some(info) = regular(&path)? {
            latest = latest.max(info.modified()?);
            if name != "benchmark-attempts.json" {
                required.extend(read::<Vec<Key>>(&path)?.into_iter().map(|entry| entry.key));
            }
        }
    }
    for path in fault_cases(root)? {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("Non-UTF-8 fault case name"))?;
        for journal in ["churn.jsonl", "multipart.jsonl"] {
            if let Some(info) = regular(&path.join(journal))?
                && info.modified()? > history_time
            {
                return Err(invalid(format!(
                    "Fault history predates {name}/{journal}; run make verify"
                )));
            }
        }
        let status: CaseStatus = read(&path.join("status.json"))?;
        if status.passed {
            cases.push(fault::summarize(&path, name)?);
        } else {
            failed.push(name.to_owned());
        }
        if name.starts_with("fault-multipart-") {
            let publication = path.join("multipart-published.json");
            if let Some(info) = regular(&publication)? {
                latest = latest.max(info.modified()?);
                confirmed.extend(
                    read::<Vec<Key>>(&publication)?
                        .into_iter()
                        .map(|entry| entry.key),
                );
            }
        }
    }
    let client_required = required.len();
    let unacknowledged_publications = confirmed.difference(&required).count();
    required.extend(confirmed);
    let readback_path = root.join("reconciliation.json");
    let replica_path = root.join("replica-byte-audit.json");
    let readback: Value = read(&readback_path)?;
    let replica: Value = read(&replica_path)?;
    let body: BodyReadback = serde_json::from_value(readback.clone()).map_err(io::Error::other)?;
    let physical: ReplicaBytes =
        serde_json::from_value(replica.clone()).map_err(io::Error::other)?;
    let readback_time = fs::metadata(readback_path)?.modified()?;
    if body.objects_verified < required.len()
        || physical.objects != required.len()
        || readback_time < latest
        || fs::metadata(replica_path)?.modified()? < readback_time
    {
        return Err(invalid(
            "Final verification is stale; run make verify against all histories",
        ));
    }
    body.validate()?;
    physical.validate()?;
    let fixture: Value = read(&root.join("fixture.json"))?;
    Ok(json!({
        "fixture": field(&fixture, "id")?,
        "passed_cases": cases.len(),
        "failed_cases_preserved": failed,
        "cases": cases,
        "cumulative_ack_objects": acknowledgments,
        "cumulative_attempts": attempts,
        "optional_attempts_present": body.objects_verified - client_required,
        "observed_publications_without_client_ack": unacknowledged_publications,
        "final_reconciliation": readback,
        "final_replica_bytes": replica,
        "scope": "one host; independent paced SDK reader/writer; saved failures remain failures",
    }))
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let report = match args.as_slice() {
        [mode]
            if mode == "metadata-revision"
                || mode == "metadata-proof"
                || mode == "fault-target"
                || mode == "topology" =>
        {
            const LIMIT: u64 = 4 * 1024 * 1024;
            let mut input = Vec::new();
            io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input)?;
            if input.len() as u64 > LIMIT {
                return Err(invalid("Runtime evidence exceeds 4 MiB"));
            }
            let request = serde_json::from_slice(&input).map_err(io::Error::other)?;
            if mode == "topology" {
                topology::evaluate(request)?
            } else if mode == "fault-target" {
                placement::target(request)?
            } else if mode == "metadata-revision" {
                metadata::revision(request)?
            } else {
                metadata::proof(request)?
            }
        }
        [root] => summarize(Path::new(root))?,
        [mode, path] if mode == "resources" => resources::report(Path::new(path))?,
        [mode, path] if mode == "fault-observations" => fault::observations(Path::new(path))?,
        _ => {
            return Err(invalid(
                "Usage: seaweedfs-saved-report RESULTS_DIR | resources WINDOW | fault-observations CASE_DIR | fault-target | metadata-revision | metadata-proof | topology",
            ));
        }
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &report).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()
}

fn main() {
    if let Err(error) = run() {
        eprintln!("seaweedfs-saved-report: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
