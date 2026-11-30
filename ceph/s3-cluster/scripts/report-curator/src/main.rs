//! Reconcile saved RGW witnesses and native proofs without contacting the lab.
mod audit;
mod identity;
mod runtime;
mod traffic;

use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, Metadata},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| invalid(format!("Missing evidence field {key}")))
}

fn array(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("Expected an evidence array"))
}

fn string(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .ok_or_else(|| invalid("Expected an evidence string"))
}

fn counter(value: &Value) -> io::Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| invalid("Expected a nonnegative evidence count"))
}

fn optional_metadata(path: &Path) -> io::Result<Option<Metadata>> {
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

fn regular(path: &Path) -> io::Result<Metadata> {
    optional_metadata(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))
}

fn open(path: &Path) -> io::Result<File> {
    regular(path)?;
    File::open(path)
}

fn read(path: &Path) -> io::Result<Value> {
    serde_json::from_reader(BufReader::new(open(path)?))
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

const MANIFESTS: [&str; 3] = [
    "manifest.json",
    "cases-manifest.json",
    "benchmark-manifest.json",
];
const BAD_BODY_COUNTS: [&str; 4] = [
    "missing_acknowledged_keys",
    "corrupt_objects",
    "stale_versions",
    "extra_or_duplicate_keys",
];

fn modified(root: &Path, name: &str) -> io::Result<SystemTime> {
    let path = root.join(name);
    optional_metadata(&path)?
        .ok_or_else(|| invalid(format!("Missing evidence timestamp: {}", path.display())))?
        .modified()
}

fn freshness(root: &Path) -> io::Result<()> {
    let mut latest = modified(root, "fault-history.json")?;
    for name in MANIFESTS.into_iter().chain(["benchmark-attempts.json"]) {
        if let Some(info) = optional_metadata(&root.join(name))? {
            latest = latest.max(info.modified()?);
        }
    }
    let native_state = modified(root, "native-state.json")?;
    let reconciliation = modified(root, "reconciliation.json")?;
    for (name, stamp) in [
        ("native-state", native_state),
        ("native-audit", modified(root, "native-audit.json")?),
        ("reconciliation", reconciliation),
    ] {
        if stamp < latest {
            return Err(invalid(format!("Proof predates witness: {name}")));
        }
    }
    if native_state < reconciliation {
        return Err(invalid("Native state predates body readback"));
    }
    Ok(())
}

fn acknowledged_count(history: &[Value], required: &mut BTreeSet<String>) -> io::Result<usize> {
    let mut count = 0;
    for value in history {
        match field(value, "acked")?.as_bool() {
            Some(true) => {
                required.insert(string(field(field(value, "object")?, "key")?)?.to_owned());
                count += 1;
            }
            Some(false) => {}
            None => return Err(invalid("Expected a boolean ACK outcome")),
        }
    }
    Ok(count)
}

fn fault_directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut cases = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"fault-") {
            continue;
        }
        let name = name
            .to_str()
            .ok_or_else(|| invalid("Non-UTF-8 fault case name"))?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(invalid(format!("Linked fault evidence: {name}")));
        }
        if kind.is_dir() {
            cases.push(entry.path());
        }
    }
    cases.sort_unstable();
    Ok(cases)
}

fn saved_cases(root: &Path) -> io::Result<Vec<Value>> {
    let mut cases = Vec::new();
    for directory in fault_directories(root)? {
        let name = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("Non-UTF-8 fault case name"))?;
        let mut status = read(&directory.join("status.json"))?;
        if status.get("reason").and_then(Value::as_str) == Some("case not completed") {
            return Err(invalid(format!("Unfinished case {name}")));
        }
        let passed = field(&status, "passed")?
            .as_bool()
            .ok_or_else(|| invalid(format!("Expected a boolean fault verdict: {name}")))?;
        let summary = status
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid case status"))?;
        summary.entry("case").or_insert_with(|| json!(name));
        if passed {
            let mut result = read(&directory.join("result.json"))?;
            result
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid case result"))?
                .remove("native_audit");
            summary.insert("result".into(), result);
        }
        cases.push(status);
    }
    Ok(cases)
}

fn summarize(root: &Path) -> io::Result<Value> {
    let mut required = BTreeSet::new();
    for name in MANIFESTS {
        let path = root.join(name);
        if optional_metadata(&path)?.is_some() {
            for item in array(&read(&path)?)? {
                required.insert(string(field(item, "key")?)?.to_owned());
            }
        }
    }
    let history = read(&root.join("fault-history.json"))?;
    let history = array(&history)?;
    let acknowledged = acknowledged_count(history, &mut required)?;
    let body = read(&root.join("reconciliation.json"))?;
    let verified = counter(field(&body, "objects_verified")?)?;
    if verified < required.len() as u64
        || BAD_BODY_COUNTS
            .into_iter()
            .any(|name| body[name].as_u64() != Some(0))
    {
        return Err(invalid("Body/ACK reconciliation failed"));
    }
    freshness(root)?;
    let fixture = read(&root.join("fixture.json"))?;
    let native_facts = read(&root.join("native-state.json"))?;
    let identity = identity::State::validate(&native_facts)?.identity();
    let audit = read(&root.join("native-audit.json"))?;
    if &identity != field(&fixture, "native_identity")?
        || field(field(&audit, "status")?, "fsid")? != field(&identity, "fsid")?
    {
        return Err(invalid("Native proof belongs to another fixture"));
    }
    audit::validate(&audit, field(&identity, "osds")?)?;
    Ok(json!({
        "fixture": field(&fixture, "id")?,
        "attempts": history.len(),
        "ack_objects": acknowledged,
        "optional_attempts_present": verified - required.len() as u64,
        "reconciliation": body,
        "native_pgs_deep_scrubbed": field(&audit, "pgs")?,
        "copies_per_pg": 3,
        "distinct_hosts_per_pg": 3,
        "cases": saved_cases(root)?,
        "scope": "external complete S3 bodies plus native all-PG placement/fresh deep-scrub proof; no independent BlueStore decoder",
    }))
}

fn native_request() -> io::Result<Value> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut request)?;
    if request.len() as u64 > LIMIT {
        return Err(invalid("Native state request is oversized"));
    }
    serde_json::from_slice(&request).map_err(io::Error::other)
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let report = match args.as_slice() {
        [flag] if flag == "--source-sha256" => {
            let mut output = io::stdout().lock();
            writeln!(output, "{}", env!("REPORT_SOURCE_SHA256"))?;
            return output.flush();
        }
        [flag, root] if flag == "--traffic-history" => traffic::history(Path::new(root))?,
        [flag, root, case] if flag == "--traffic-report" => traffic::report(Path::new(root), case)?,
        [flag, source, output] if flag == "--traffic-prefix" => {
            traffic::prefix(Path::new(source), Path::new(output), &native_request()?)?
        }
        [mode, operation] if mode == "--native-state" || mode == "--runtime-state" => {
            let request = native_request()?;
            let evaluate = if mode == "--runtime-state" {
                runtime::evaluate
            } else {
                identity::evaluate
            };
            evaluate(
                operation
                    .to_str()
                    .ok_or_else(|| invalid("Invalid native state operation"))?,
                &request,
            )?
        }
        [root] => summarize(Path::new(root))?,
        _ => {
            return Err(invalid(
                "Usage: ceph-saved-report ROOT | --native-state OP | --runtime-state OP | --traffic-history ROOT | --traffic-report ROOT CASE | --traffic-prefix SOURCE OUTPUT",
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
        eprintln!("ceph-saved-report: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
