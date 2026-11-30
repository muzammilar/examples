//! Reduce saved S3 witnesses and native proofs; never query or repair storage.
mod recovery;
mod resources;
mod runtime;
mod traffic;

use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};
type Result<T> = io::Result<T>;
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
fn read(path: &Path) -> Result<Value> {
    serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| invalid(format!("Missing report field {key}")))
}
fn array(value: &Value) -> Result<&Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| invalid("Expected saved record array"))
}
fn integer(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| invalid("Expected nonnegative saved count"))
}
fn boolean(value: &Value) -> Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| invalid("Expected saved boolean verdict"))
}
fn key(value: &Value) -> Result<String> {
    field(value, "key")?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Expected object key"))
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}
fn records_count(path: &Path) -> Result<u64> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut count = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if !line.ends_with('\n') {
            return Err(invalid(format!(
                "Incomplete durable journal: {}",
                path.display()
            )));
        }
        serde_json::from_str::<Value>(&line)
            .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
        count += 1;
    }
    Ok(count)
}
fn summarize(root: &Path) -> Result<Value> {
    let histories = read(&root.join("fault-history.json"))?;
    let mut required = BTreeSet::new();
    let mut acknowledged = 0_u64;
    for history in array(&histories)? {
        if boolean(field(history, "acked")?)? {
            required.insert(key(field(history, "object")?)?);
            acknowledged += 1;
        }
    }
    for name in ["manifest", "cases-manifest", "benchmark-manifest"] {
        let path = root.join(format!("{name}.json"));
        if path.exists() {
            for object in array(&read(&path)?)? {
                required.insert(key(object)?);
            }
        }
    }
    let reconciliation = read(&root.join("reconciliation.json"))?;
    // Older projections without a ring/copy inventory retain their original reader.
    let placement = if recovery::has_placement(root)? {
        Some(recovery::placement(root)?)
    } else {
        None
    };
    let physical = match &placement {
        Some(proof) => proof["physical_report"].clone(),
        None => read(&root.join("physical-recovery.json"))?,
    };
    let verified = integer(field(&reconciliation, "objects_verified")?)?;
    if verified < required.len() as u64 {
        return Err(invalid("Stale reconciliation; run make verify"));
    }
    for name in [
        "missing_acknowledged_keys",
        "corrupt_objects",
        "stale_versions",
        "extra_or_duplicate_keys",
    ] {
        if truthy(field(&reconciliation, name)?) {
            return Err(invalid("Failed final reconciliation"));
        }
    }
    let reconciled = root.join("reconciliation.json").metadata()?.modified()?;
    let history_time = root.join("fault-history.json").metadata()?.modified()?;
    for name in ["physical-baseline.json", "physical-recovery.json"] {
        if root.join(name).metadata()?.modified()? < reconciled {
            return Err(invalid(
                "Native audit predates final S3 readback; run make verify",
            ));
        }
    }
    let baseline = root.join("physical-baseline.json");
    if baseline.metadata()?.modified()? < history_time {
        return Err(invalid(
            "Native audit predates a new history; run make verify",
        ));
    }
    if integer(field(&physical, "baseline_blocks")?)? != array(&read(&baseline)?)?.len() as u64 {
        return Err(invalid("Failed native all-copy audit"));
    }
    for name in [
        "missing_native_replicas",
        "misplaced_live_blocks",
        "corrupt_blocks",
    ] {
        if truthy(field(&physical, name)?) {
            return Err(invalid("Failed native all-copy audit"));
        }
    }
    let mut directories = fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>>>()?;
    directories.sort();
    let mut cases = Vec::new();
    for case in directories {
        let Some(name) = case.file_name() else {
            continue;
        };
        if !name.as_encoded_bytes().starts_with(b"fault-") || !case.is_dir() {
            continue;
        }
        let name = name.to_str().ok_or_else(|| invalid("Non-UTF8 case name"))?;
        let status = read(&case.join("status.json"))?;
        let passed = boolean(field(&status, "passed")?)?;
        let mut value = json!({"case":name,"passed":passed,"external_assist":case.join("manual-recovery-assist.json").exists()});
        if passed {
            let result = read(&case.join("result.json"))?;
            for name in [
                "target",
                "mode",
                "writer",
                "reader",
                "longest_read_completion_gap_seconds",
                "phases",
                "live_prefix",
                "live_prefix_recovery",
            ] {
                value[name] = field(&result, name)?.clone();
            }
            let multipart = case.join("multipart-summary.json");
            if multipart.exists() {
                value["multipart"] = read(&multipart)?;
            }
            value["automatic_metadata_sweeps"] = json!(records_count(
                &case.join("live-repair-prefix/metadata-sweeps.jsonl")
            )?);
            value["native_final"] = read(&case.join("physical-recovery.json"))?;
        }
        cases.push(value);
    }
    let report = json!({
        "fixture":field(&read(&root.join("fixture.json"))?, "id")?,
        "cases":cases,
        "cumulative_ack_objects":acknowledged,
        "cumulative_attempted_objects":array(&histories)?.len(),
        "optional_attempts_present":verified-required.len() as u64,
        "reconciliation":reconciliation,
        "native_final":physical,
        "scope":"saved external witnesses and native proofs; failed/assisted runs retain their labels; no fresh live query",
    });
    if let Some(proof) = placement {
        recovery::captures_unchanged(root, &proof)?;
    }
    Ok(report)
}
fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let report = match args.as_slice() {
        [mode] if mode == "--source-sha256" => {
            println!("{}", env!("GARAGE_EVIDENCE_SOURCE_SHA256"));
            return io::stdout().flush();
        }
        [mode] if matches!(mode.to_str(), Some("recovery" | "runtime" | "traffic")) => {
            let mut raw = Vec::new();
            io::stdin()
                .take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut raw)?;
            if raw.len() > 32 * 1024 * 1024 {
                return Err(invalid("Oversized native recovery request"));
            }
            if mode == "traffic" {
                traffic::request(&raw)?
            } else {
                let request = serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
                if mode == "runtime" {
                    runtime::request(&request)?
                } else {
                    recovery::request(&request)?
                }
            }
        }
        [mode, root] if mode == "placement" => recovery::placement(Path::new(root))?,
        [root] => summarize(Path::new(root))?,
        [mode, path] if mode == "resources" => resources::report(Path::new(path))?,
        _ => {
            return Err(invalid(
                "Usage: garage-saved-report RESULTS_DIR | resources WINDOW | placement RESULTS_DIR | (recovery|runtime|traffic) < request.json | --source-sha256",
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
        eprintln!("garage-saved-report: {error}");
        std::process::exit(1);
    }
}
#[cfg(test)]
mod tests;
