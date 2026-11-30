//! Render one retained ClickStack case without starting a backend or editing its evidence.
mod gate;
mod journal;

use chrono::{DateTime, FixedOffset};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

type Result<T> = io::Result<T>;
type Stamp = DateTime<FixedOffset>;
const FILE_LIMIT: u64 = 32 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn regular(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if (directory && metadata.is_dir()) || (!directory && metadata.is_file()) => {
            Ok(true)
        }
        Ok(_) => Err(invalid(format!(
            "Unexpected evidence path type: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn directories(path: &Path) -> Result<Vec<PathBuf>> {
    if !regular(path, true)? {
        return Ok(Vec::new());
    }
    let mut children = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(invalid(format!(
                "Unexpected linked evidence: {}",
                entry.path().display()
            )));
        }
        if kind.is_dir() {
            children.push(entry.path())
        }
    }
    children.sort();
    Ok(children)
}

fn bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    if !regular(path, false)? {
        return Ok(None);
    }
    let mut body = Vec::new();
    File::open(path)?
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut body)?;
    if body.len() as u64 > FILE_LIMIT {
        return Err(invalid(format!("Oversized evidence: {}", path.display())));
    }
    Ok(Some(body))
}

fn parse(path: &Path, body: &[u8]) -> Result<Value> {
    serde_json::from_slice(body).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn load(path: &Path) -> Result<Value> {
    let body =
        bytes(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))?;
    parse(path, &body)
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| invalid(format!("Missing {name}")))
}

fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn uint(value: &Value, name: &str) -> Result<u64> {
    field(value, name)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn sha256(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

fn stamp(value: &str) -> Result<Stamp> {
    DateTime::parse_from_rfc3339(value).map_err(io::Error::other)
}

fn selected_fields(value: &Value, names: &[&str]) -> Result<Map<String, Value>> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Expected native evidence object"))?;
    Ok(names
        .iter()
        .filter_map(|name| {
            object
                .get(*name)
                .map(|value| (name.to_string(), value.clone()))
        })
        .collect())
}

fn mongo_receipt(value: &Value, raw: &[u8]) -> Result<Value> {
    let mut receipt = selected_fields(value, &["set", "term", "myState", "date"])?;
    let members = field(value, "members")?
        .as_array()
        .ok_or_else(|| invalid("Invalid native membership"))?;
    let members = members
        .iter()
        .map(|member| {
            selected_fields(
                member,
                &[
                    "name",
                    "health",
                    "stateStr",
                    "self",
                    "optimeDate",
                    "lastAppliedWallTime",
                    "lastDurableWallTime",
                ],
            )
        })
        .collect::<Result<Vec<_>>>()?;
    receipt.insert("members".into(), json!(members));
    receipt.insert("raw_sha256".into(), sha256(raw).into());
    Ok(receipt.into())
}

fn receipts(case: &Path, report: &mut Value) -> Result<()> {
    for name in [
        "source.json",
        "publication.json",
        "filesystem.json",
        "fault.json",
        "fault-other-roles.json",
        "metadata-before.json",
        "metadata-primary-killed.json",
        "metadata-elected-while-primary-down.json",
        "metadata-restored.json",
        "metadata-session-probes.json",
        "before/disk.json",
        "after/disk.json",
        "before/native-parts.json",
        "after/native-parts.json",
    ] {
        let metadata = Path::new(name);
        if let Some(parent) = metadata.parent().filter(|p| !p.as_os_str().is_empty())
            && !regular(&case.join(parent), true)?
        {
            continue;
        }
        let path = case.join(metadata);
        let Some(raw) = bytes(&path)? else { continue };
        let value = parse(&path, &raw)?;
        report[name] = match name {
            "metadata-before.json"
            | "metadata-elected-while-primary-down.json"
            | "metadata-restored.json" => mongo_receipt(&value, &raw)?,
            "fault.json" => {
                let mut value = value;
                let probes = field(&value, "api_probes")?
                    .as_array()
                    .ok_or_else(|| invalid("Invalid API probes"))?;
                let probes = probes
                    .iter()
                    .map(|probe| selected_fields(probe, &["status", "replica", "error"]))
                    .collect::<Result<Vec<_>>>()?;
                value["api_probes"] = json!(probes);
                value
            }
            _ => value,
        };
    }
    Ok(())
}

fn roles(case: &Path, report: &mut Value) -> Result<()> {
    let evidence = load(&case.join("roles.json"))?;
    let evidence = evidence
        .as_object()
        .ok_or_else(|| invalid("Invalid role receipts"))?;
    let (mut cores, mut memory) = (0_u64, 0_u64);
    let mut roles = Map::new();
    for (role, row) in evidence {
        let host = field(row, "HostConfig")?;
        let cpu = uint(host, "NanoCpus")?;
        let bytes = uint(host, "Memory")?;
        cores = cores
            .checked_add(cpu)
            .ok_or_else(|| invalid("CPU budget overflow"))?;
        memory = memory
            .checked_add(bytes)
            .ok_or_else(|| invalid("Memory budget overflow"))?;
        roles.insert(
            role.to_owned(),
            json!({
                "image_id": field(row, "Image")?,
                "container_id": field(row, "Id")?,
                "cpu_limit": cpu as f64 / 1e9,
                "memory_limit_bytes": bytes,
            }),
        );
    }
    report["roles"] = roles.into();
    report["effective_backend_limits"] = json!({
        "cpu": cores as f64 / 1e9,
        "memory_bytes": memory,
        "note": "Original case metadata memory value 12 GiB denotes the maximum budget; effective sum is 11.25 GiB, not an equal-memory performance comparison",
    });
    Ok(())
}

fn readbacks(case: &Path, identifier: &str) -> Result<Map<String, Value>> {
    let mut readbacks = Map::new();
    for directory in directories(&case.join("readbacks"))? {
        let path = directory.join("readback.json");
        let Some(raw) = bytes(&path)? else { continue };
        let mut value = parse(&path, &raw)?;
        if value["backend"] != "clickstack" || value["fixture"]["run"] != identifier {
            return Err(invalid(format!(
                "Readback does not belong to this case: {}",
                path.display()
            )));
        }
        let signals = value
            .get_mut("signals")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("Invalid readback signals"))?;
        for signal in signals.values_mut() {
            let counts = signal
                .get_mut("counts")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| invalid("Invalid readback counts"))?;
            journal::compact_ids(counts, "missing_acknowledged_ids")?;
            journal::compact_ids(counts, "unexpected_ids")?;
        }
        value["raw_report_sha256"] = sha256(&raw).into();
        let name = path
            .strip_prefix(case)
            .map_err(io::Error::other)?
            .to_str()
            .ok_or_else(|| invalid("Invalid readback filename"))?;
        readbacks.insert(name.into(), value);
    }
    Ok(readbacks)
}

fn resource_path(resource: &str) -> Result<&Path> {
    let path = Path::new(resource);
    let id = path
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix("resources-"))
        .and_then(|name| name.strip_suffix(".jsonl"));
    if path.parent() != Some(Path::new("results"))
        || !id.is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(invalid("Expected results/resources-<run>.jsonl"));
    }
    Ok(path)
}

fn resources(
    path: &Path,
    kind: &str,
    window: Option<(Stamp, Stamp)>,
    report: &mut Value,
) -> Result<()> {
    let body = bytes(path)?
        .ok_or_else(|| invalid(format!("Missing resource capture: {}", path.display())))?;
    journal::check_resource_window(path, &body, kind, window)?;
    let prefix = format!("{kind}:publish,{kind}:kill,{kind}:recovery");
    report["resources"] = docker_resource_reducer::reduce(path, body.as_slice(), Some(&prefix))?;
    report["resource_history_sha256"] = sha256(&body).into();
    Ok(())
}

fn report(root: &Path, identifier: &str, resource: &str) -> Result<PathBuf> {
    if identifier.len() != 32
        || !identifier
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("Expected a completed case ID"));
    }
    let resource = root.join(resource_path(resource)?);
    let results = root.join("results");
    let cases = results.join("cases");
    let case = cases.join(identifier);
    for path in [&results, &cases, &case] {
        if !regular(path, true)? {
            return Err(invalid(format!(
                "Missing case directory: {}",
                path.display()
            )));
        }
    }
    let metadata = load(&case.join("case.json"))?;
    let kind = text(&metadata, "kind")?;
    let fixture = load(&case.join("fixture.json"))?;
    if text(&fixture, "run")? != identifier {
        return Err(invalid("Case and fixture IDs differ"));
    }
    let status = load(&case.join("status.json"))?;
    let passed = field(&status, "passed")?
        .as_bool()
        .ok_or_else(|| invalid("Invalid case verdict"))?;
    let mut report =
        json!({"case": identifier, "metadata": metadata, "fixture": fixture, "status": status});
    receipts(&case, &mut report)?;
    roles(&case, &mut report)?;
    let readbacks = readbacks(&case, identifier)?;
    if passed
        && !readbacks
            .values()
            .any(|readback| readback["common_projection_passed"] == true)
    {
        return Err(invalid(
            "Passed case lacks a successful independent readback",
        ));
    }
    report["readbacks"] = readbacks.into();
    let telemetry = case.join("telemetry");
    let (batches, window) = journal::batches(&telemetry)?;
    journal::verify_fence(&telemetry, &batches, passed)?;
    report["source_batches"] = batches;
    if regular(&telemetry, true)? && regular(&telemetry.join("reader"), true)? {
        let path = telemetry.join("reader/reads.jsonl");
        if let Some(raw) = bytes(&path)? {
            report["live_reader"] = journal::reader(&path, &raw)?
        }
    }
    resources(&resource, kind, window, &mut report)?;
    let output = results.join("reports");
    if !regular(&output, true)? {
        fs::create_dir(&output)?
    }
    let destination = output.join(format!("{identifier}.json"));
    if let Some(raw) = bytes(&destination)?
        && parse(&destination, &raw)? == report
    {
        return Ok(destination);
    }
    let mut staging = tempfile::NamedTempFile::new_in(&output)?;
    serde_json::to_writer_pretty(&mut staging, &report).map_err(io::Error::other)?;
    writeln!(staging)?;
    staging.as_file().sync_all()?;
    staging.persist(&destination).map_err(io::Error::other)?;
    File::open(output)?.sync_all()?;
    Ok(destination)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.as_slice() == ["--source-sha256"] {
        println!("{}", env!("CASE_GATE_SOURCE_SHA256"));
        return io::stdout().flush();
    }
    if let [flag, mode, root] = args.as_slice()
        && flag == "--gate"
    {
        let root = Path::new(root);
        let root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            env::current_dir()?.join(root)
        };
        let mut raw = Vec::new();
        io::stdin().take(FILE_LIMIT + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > FILE_LIMIT {
            return Err(invalid("Oversized case gate request"));
        }
        let request = serde_json::from_slice(&raw).map_err(io::Error::other)?;
        let result = gate::evaluate(
            &root,
            mode.to_str().ok_or_else(|| invalid("Expected gate mode"))?,
            &request,
        )?;
        let mut output = io::stdout().lock();
        serde_json::to_writer(&mut output, &result).map_err(io::Error::other)?;
        writeln!(output)?;
        return output.flush();
    }
    let [case, resource] = args.as_slice() else {
        return Err(invalid("Expected CASE RESOURCE"));
    };
    let (case, resource) = case
        .to_str()
        .zip(resource.to_str())
        .ok_or_else(|| invalid("CASE and RESOURCE must be UTF-8"))?;
    println!(
        "{}",
        report(&env::current_dir()?, case, resource)?.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
