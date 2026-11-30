//! Reconcile saved RustFS witnesses and native proofs without contacting storage.
mod topology;
mod traffic;

use serde_json::{Map, Value, json};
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
const BAD_BODY_COUNTS: [&str; 4] = [
    "missing_acknowledged_keys",
    "corrupt_objects",
    "stale_versions",
    "extra_or_duplicate_keys",
];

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

fn object(value: &Value) -> io::Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| invalid("Expected an evidence object"))
}

fn insert_key(entry: &Value, required: &mut BTreeSet<String>) -> io::Result<()> {
    let key = field(entry, "key")?
        .as_str()
        .ok_or_else(|| invalid("Expected an object key"))?;
    required.insert(key.to_owned());
    Ok(())
}

fn regular(path: &Path) -> io::Result<Metadata> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_file() {
        return Err(invalid(format!(
            "Not a regular evidence file: {}",
            path.display()
        )));
    }
    Ok(info)
}

fn read(path: &Path) -> io::Result<Value> {
    regular(path)?;
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn optional_metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match regular(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn witness(root: &Path) -> io::Result<(u64, usize, usize)> {
    let mut required = BTreeSet::new();
    for name in MANIFESTS {
        let path = root.join(name);
        if optional_metadata(&path)?.is_some() {
            for item in array(&read(&path)?)? {
                insert_key(item, &mut required)?;
            }
        }
    }
    let histories = read(&root.join("fault-history.json"))?;
    let entries = array(&histories)?;
    let mut acknowledged = 0;
    for entry in entries {
        match field(entry, "acked")?.as_bool() {
            Some(true) => {
                insert_key(field(entry, "object")?, &mut required)?;
                acknowledged += 1;
            }
            Some(false) => {}
            None => return Err(invalid("Expected a boolean ACK outcome")),
        }
    }
    Ok((required.len() as u64, entries.len(), acknowledged))
}

fn freshness(root: &Path) -> io::Result<()> {
    let mut latest = regular(&root.join("fault-history.json"))?.modified()?;
    for name in MANIFESTS.into_iter().chain(["benchmark-attempts.json"]) {
        if let Some(info) = optional_metadata(&root.join(name))? {
            latest = latest.max(info.modified()?);
        }
    }
    let readback = regular(&root.join("reconciliation.json"))?.modified()?;
    if readback < latest {
        return Err(invalid(
            "Body readback predates a saved witness; run make verify",
        ));
    }
    let baseline = regular(&root.join("physical-baseline.json"))?.modified()?;
    for name in [
        "physical-recovery.json",
        "native-health.json",
        "heal-status.json",
    ] {
        let stamp = regular(&root.join(name))?.modified()?;
        if stamp < latest {
            return Err(invalid(
                "Native proof predates a saved witness; run make verify",
            ));
        }
        if name != "heal-status.json" && stamp < readback {
            return Err(invalid(
                "Native proof predates full body readback; run make verify",
            ));
        }
        if name == "physical-recovery.json" && stamp < baseline {
            return Err(invalid(
                "Physical proof predates its fingerprint baseline; run make verify",
            ));
        }
    }
    Ok(())
}

fn native_proof(root: &Path, required: u64) -> io::Result<Value> {
    rustfs_physical_audit::health::saved_proof(
        &read(&root.join("heal-status.json"))?,
        &read(&root.join("native-health.json"))?,
        required,
    )
    .map_err(|error| invalid(format!("Native proof rejected: {error}")))
}

fn validate_physical(
    physical: &Value,
    baseline: &Value,
    required: u64,
    identity: &Value,
) -> io::Result<()> {
    let deployment = field(identity, "deployment")?;
    if field(baseline, "deployment")? != deployment
        || field(physical, "native_deployment")? != deployment
    {
        return Err(invalid(
            "Physical proofs belong to another native deployment",
        ));
    }
    let copies = required
        .checked_mul(4)
        .ok_or_else(|| invalid("Metadata copy count overflow"))?;
    if physical["objects"].as_u64() != Some(required)
        || physical["physical_metadata_copies"].as_u64() != Some(copies)
        || physical["missing_metadata_copies"].as_u64() != Some(0)
        || physical["changed_payload_fingerprints"].as_u64() != Some(0)
    {
        return Err(invalid("Failed or stale native physical evidence"));
    }
    let mut files = 0;
    for slots in object(field(baseline, "parts")?)?.values() {
        for parts in object(slots)?.values() {
            files += object(parts)?.len() as u64;
        }
    }
    if physical["retained_immutable_payload_files"].as_u64() != Some(files) {
        return Err(invalid(
            "Physical proof does not cover the retained golden files",
        ));
    }
    Ok(())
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
        let mut status = object(&read(&directory.join("status.json"))?)?.clone();
        if status.get("reason").and_then(Value::as_str) == Some("case not completed") {
            return Err(invalid(format!("Fault case has not completed: {name}")));
        }
        let passed = status
            .get("passed")
            .and_then(Value::as_bool)
            .ok_or_else(|| invalid(format!("Expected a boolean fault verdict: {name}")))?;
        status.entry("case").or_insert_with(|| json!(name));
        if passed {
            let result = read(&directory.join("result.json"))?;
            for key in [
                "mode",
                "target",
                "writer",
                "reader",
                "phases",
                "longest_read_completion_gap_seconds",
                "live_prefix",
                "live_prefix_recovery",
                "live_prefix_readback",
            ] {
                status.insert(key.into(), field(&result, key)?.clone());
            }
        }
        cases.push(Value::Object(status));
    }
    Ok(cases)
}

fn summarize(root: &Path) -> io::Result<Value> {
    let (required, attempts, acknowledged) = witness(root)?;
    let reconciliation = read(&root.join("reconciliation.json"))?;
    let verified = reconciliation["objects_verified"]
        .as_u64()
        .ok_or_else(|| invalid("Expected a nonnegative verified object count"))?;
    if verified < required
        || BAD_BODY_COUNTS
            .into_iter()
            .any(|key| reconciliation[key].as_u64() != Some(0))
    {
        return Err(invalid("Failed or stale complete-body reconciliation"));
    }
    freshness(root)?;
    let native = native_proof(root, required)?;
    let identity = field(&native, "identity")?;
    let fixture = read(&root.join("fixture.json"))?;
    if identity != field(&fixture, "native_identity")?
        || read(&root.join("native-formats.json"))? != *identity
    {
        return Err(invalid(
            "Native/physical identities differ from the bound fixture",
        ));
    }
    let physical = read(&root.join("physical-recovery.json"))?;
    let baseline = read(&root.join("physical-baseline.json"))?;
    validate_physical(&physical, &baseline, required, identity)?;
    Ok(json!({
        "fixture": field(&fixture, "id")?,
        "cases": saved_cases(root)?,
        "cumulative_attempts": attempts,
        "cumulative_ack_objects": acknowledged,
        "optional_attempts_present": verified - required,
        "reconciliation": reconciliation,
        "physical": physical,
        "native_heal_counters": field(&native, "heal_counters")?,
        "scope": "external whole-body readback, four metadata paths and retained immutable payload fingerprints; inline decoding/canonical repair remains native",
    }))
}

fn request_input() -> io::Result<Value> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut raw = Vec::new();
    io::stdin().take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(invalid("Oversized evidence request"));
    }
    serde_json::from_slice(&raw).map_err(io::Error::other)
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let mut output = io::stdout().lock();
    let report = match args.as_slice() {
        [flag] if flag == "--source-sha256" => {
            writeln!(output, "{}", env!("REPORT_SOURCE_SHA256"))?;
            return output.flush();
        }
        [flag, root] if flag == "--traffic-history" => traffic::history(Path::new(root))?,
        [flag, root, case] if flag == "--traffic-report" => traffic::report(Path::new(root), case)?,
        [flag, source, output] if flag == "--traffic-prefix" => {
            traffic::prefix(Path::new(source), Path::new(output), &request_input()?)?
        }
        [flag, operation] if flag == "--topology" => {
            let input = request_input()?;
            topology::request(
                operation
                    .to_str()
                    .ok_or_else(|| invalid("Invalid topology operation"))?,
                &input,
            )?
        }
        [root] => summarize(Path::new(root))?,
        _ => {
            return Err(invalid(
                "Usage: rustfs-saved-report ROOT | --traffic-history ROOT | --traffic-report ROOT CASE | --topology OPERATION < JSON | --traffic-prefix SOURCE OUTPUT < JSON",
            ));
        }
    };
    serde_json::to_writer_pretty(&mut output, &report).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()
}

fn main() {
    if let Err(error) = run() {
        eprintln!("rustfs-saved-report: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
