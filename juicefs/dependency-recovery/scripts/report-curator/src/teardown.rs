//! Qualify cleanup against the complete stopped deployment and durable journals.

use super::{evidence, field, invalid, real_directory, regular, string};
use chrono::DateTime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

const SERVICES: [&str; 15] = [
    "etcd1",
    "etcd2",
    "etcd3",
    "filer1",
    "filer2",
    "files-reader",
    "files-writer",
    "master1",
    "master2",
    "master3",
    "metadata",
    "s3",
    "volume1",
    "volume2",
    "volume3",
];
const OPTIONAL: &str = "cold-reader";
const PROJECT: &str = "com.docker.compose.project";
const SERVICE: &str = "com.docker.compose.service";
const WORKDIR: &str = "com.docker.compose.project.working_dir";

fn root(value: &str) -> io::Result<&Path> {
    let path = Path::new(value);
    real_directory(path)?;
    if path.canonicalize()? != path {
        return Err(invalid("Invalid owned teardown receipt"));
    }
    Ok(path)
}

fn journal_digests(results: &Path) -> io::Result<Value> {
    let journals = results.join("journals");
    let entries = match fs::symlink_metadata(&journals) {
        Ok(info) if info.is_dir() => fs::read_dir(&journals)?,
        Ok(_) => return Err(invalid("Invalid example-owned journal directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(json!({})),
        Err(error) => return Err(error),
    };
    let mut digests = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().ends_with(b".jsonl") {
            continue;
        }
        let path = entry.path();
        let mut file =
            regular(&path)?.ok_or_else(|| invalid("Journal disappeared during teardown proof"))?;
        let name = name
            .to_str()
            .ok_or_else(|| invalid("Invalid journal name"))?;
        let mut sha = Sha256::new();
        io::copy(&mut file, &mut sha)?;
        digests.insert(format!("journals/{name}"), format!("{:x}", sha.finalize()));
    }
    Ok(json!(digests))
}

fn clean_stop(rows: &Value) -> io::Result<Value> {
    let unclean =
        || invalid("Owned shutdown was not clean; retain state and inspect exit receipts");
    let mut owned = BTreeMap::new();
    for row in rows.as_array().ok_or_else(unclean)? {
        let role = string(row, "role").map_err(|_| unclean())?;
        let finished = string(row, "finished_at").map_err(|_| unclean())?;
        if !(SERVICES.contains(&role) || role == OPTIONAL)
            || owned.insert(role, row).is_some()
            || DateTime::parse_from_rfc3339(finished).is_err()
            || finished.starts_with("0001-")
            || row["running"] != false
            || row["exit_code"].as_i64() != Some(0)
            || row["oom"] != false
        {
            return Err(unclean());
        }
    }
    if SERVICES.iter().any(|role| !owned.contains_key(role)) {
        return Err(unclean());
    }
    Ok(Value::Array(
        owned.values().map(|value| (*value).clone()).collect(),
    ))
}

fn stopped_observation(request: &Value) -> io::Result<Value> {
    let rows = field(request, "containers")?
        .as_array()
        .ok_or_else(|| invalid("Invalid Docker shutdown roster"))?;
    let expected_project = string(request, "project")?;
    let expected_root = string(request, "checkout")?;
    let mut containers = BTreeSet::new();
    let mut stopped = Vec::new();
    for container in rows {
        let labels = &container["Config"]["Labels"];
        let id = string(container, "Id")?;
        let state = &container["State"];
        if labels[PROJECT] != expected_project
            || labels[WORKDIR] != expected_root
            || id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !containers.insert(id)
            || state["Status"] != "exited"
            || state["Pid"].as_u64() != Some(0)
        {
            return Err(invalid(
                "Unexpected owner or process in Docker shutdown roster",
            ));
        }
        stopped.push(json!({
            "role": labels[SERVICE],
            "running": state["Running"],
            "exit_code": state["ExitCode"],
            "oom": state["OOMKilled"],
            "finished_at": state["FinishedAt"],
        }));
    }
    clean_stop(&Value::Array(stopped))
}

fn read_fence(results: &Path, fixture: &Value) -> io::Result<Value> {
    let invalid_receipt = || invalid("Invalid owned teardown receipt");
    let receipt = fixture["fenced_and_verified"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("Run down to reconcile and fence first"))?;
    let directory = Path::new(receipt);
    if !directory.starts_with(results) || directory == results || root(receipt).is_err() {
        return Err(invalid_receipt());
    }
    let load = |name| evidence(&directory.join(name))?.ok_or_else(invalid_receipt);
    let status = load("status.json")?;
    let captured = load("fixture.json")?;
    let identity = fixture["id"].as_str().filter(|value| !value.is_empty());
    if status["name"] != "down"
        || status["passed"] != true
        || identity.is_none()
        || captured["id"].as_str() != identity
    {
        return Err(invalid_receipt());
    }
    let expected = load("witness-sha256.json")?;
    let stopped = clean_stop(&load("stopped-state.json")?)?;
    if journal_digests(results)? != expected {
        return Err(invalid(
            "Teardown proof is stale; run down while preserving data",
        ));
    }
    Ok(stopped)
}

pub(super) fn check(request: &Value) -> io::Result<Value> {
    match string(request, "mode")? {
        "journals" => journal_digests(root(string(request, "results")?)?),
        "docker-stop" => stopped_observation(request),
        "receipt" => read_fence(
            root(string(request, "results")?)?,
            field(request, "fixture")?,
        ),
        "same-stopped" => {
            if clean_stop(field(request, "current")?)? != clean_stop(field(request, "expected")?)? {
                return Err(invalid(
                    "Teardown proof is stale; run down while preserving data",
                ));
            }
            Ok(Value::Null)
        }
        _ => Err(invalid("Unknown native teardown evidence mode")),
    }
}
