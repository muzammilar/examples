//! Independently bind complete publication journals to JuiceFS's native slices.

use super::{bounded_bytes, field, integer, invalid, parse, real_directory};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sha3::{
    Shake256,
    digest::{ExtendableOutput, Update, XofReader},
};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Component, Path},
};

fn read(
    root: &Path,
    relative: &Path,
    inputs: &mut BTreeMap<String, String>,
) -> io::Result<Vec<u8>> {
    let mut components = relative.components().peekable();
    let mut path = root.to_path_buf();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(invalid(
                "Audit evidence must be inside its results directory",
            ));
        };
        path.push(name);
        if components.peek().is_some() {
            real_directory(&path)?;
        }
    }
    let bytes =
        bounded_bytes(&path)?.ok_or_else(|| invalid(format!("Missing {}", path.display())))?;
    let key = relative
        .to_str()
        .ok_or_else(|| invalid("Audit evidence path must be UTF-8"))?;
    if inputs
        .insert(key.to_owned(), format!("{:x}", Sha256::digest(&bytes)))
        .is_some()
    {
        return Err(invalid("Repeated audit evidence path"));
    }
    Ok(bytes)
}

fn text<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn limit(value: &Value, name: &str, maximum: u64) -> io::Result<u64> {
    let size = integer(value, name)?;
    if !(1..=maximum).contains(&size) {
        return Err(invalid(format!("Invalid {name}: {size}")));
    }
    Ok(size)
}

struct Attempt {
    body_hash: String,
    acknowledged: Option<bool>,
}

fn corpus_hash(run: &str, sequence: usize, size: usize) -> String {
    let mut shake = Shake256::default();
    shake.update(format!("96517:{run}:{sequence}").as_bytes());
    let mut body = vec![0; size];
    shake.finalize_xof().read(&mut body);
    format!("{:x}", Sha256::digest(&body))
}

fn journal(data: &[u8], run: &str, count: usize, size: usize) -> io::Result<Vec<Attempt>> {
    if !data.ends_with(b"\n") {
        return Err(invalid(format!("Truncated/empty witness for {run}")));
    }
    let mut attempts: Vec<Option<Attempt>> = (0..count).map(|_| None).collect();
    for line in data[..data.len() - 1].split(|&byte| byte == b'\n') {
        let row = parse(line, Path::new(run))?;
        let sequence = integer(&row, "sequence")?;
        if text(&row, "run")? != run
            || sequence >= count as u64
            || integer(&row, "bytes")? != size as u64
        {
            return Err(invalid(format!(
                "Invalid witness shape for {run}:{sequence}"
            )));
        }
        let sequence = sequence as usize;
        let body_hash = text(&row, "sha256")?;
        let attempt = &mut attempts[sequence];
        match text(&row, "event")? {
            "attempt" if attempt.is_none() => {
                if body_hash != corpus_hash(run, sequence, size) {
                    return Err(invalid(format!(
                        "Incorrect corpus hash for {run}:{sequence}"
                    )));
                }
                *attempt = Some(Attempt {
                    body_hash: body_hash.to_owned(),
                    acknowledged: None,
                });
            }
            event @ ("ack" | "ambiguous") => {
                let Some(attempt) = attempt.as_mut().filter(|a| a.acknowledged.is_none()) else {
                    return Err(invalid(format!(
                        "Unordered or duplicate outcome for {run}:{sequence}"
                    )));
                };
                if body_hash != attempt.body_hash {
                    return Err(invalid(format!(
                        "Outcome differs from intent for {run}:{sequence}"
                    )));
                }
                attempt.acknowledged = Some(event == "ack");
            }
            _ => {
                return Err(invalid(format!(
                    "Duplicate/unknown event for {run}:{sequence}"
                )));
            }
        }
    }
    let complete: Vec<_> = attempts
        .into_iter()
        .enumerate()
        .map(|(sequence, attempt)| {
            attempt
                .filter(|a| a.acknowledged.is_some())
                .ok_or_else(|| invalid(format!("Unreconciled attempt for {run}:{sequence}")))
        })
        .collect::<io::Result<_>>()?;
    if !complete.iter().any(|a| a.acknowledged == Some(true)) {
        return Err(invalid(format!("Missing acknowledgements for {run}")));
    }
    Ok(complete)
}

fn object(entry: &Value, size: u64, body_hash: &str) -> io::Result<Value> {
    let Some([chunk]) = entry["chunks"].as_array().map(Vec::as_slice) else {
        return Err(invalid("Expected one contiguous chunk"));
    };
    let Some([slice]) = chunk["slices"].as_array().map(Vec::as_slice) else {
        return Err(invalid("Expected one contiguous slice"));
    };
    if integer(chunk, "index")? != 0
        || slice.get("pos").is_some_and(|v| v.as_u64() != Some(0))
        || slice.get("off").is_some_and(|v| v.as_u64() != Some(0))
        || integer(slice, "len")? != size
        || integer(slice, "size")? != size
    {
        return Err(invalid("Unexpected slice boundaries"));
    }
    let id = integer(slice, "id")?;
    if id == 0 {
        return Err(invalid("Invalid slice identity"));
    }
    let key = format!(
        "juicefs-lab/chunks/{}/{}/{id}_0_{size}",
        id / 1_000_000,
        id / 1000
    );
    Ok(json!({"key": key, "bytes": size, "sha256": body_hash}))
}

fn file_length(entry: &Value) -> io::Result<u64> {
    let attr = field(entry, "attr")?;
    if text(attr, "type")? != "regular" {
        return Err(invalid("Expected a regular file in native metadata"));
    }
    integer(attr, "length")
}

pub(super) fn validate_identity(dump: &Value, fixture: &Value) -> io::Result<()> {
    let settings = field(dump, "Setting")?;
    let uuid = text(fixture, "uuid")?;
    if uuid.is_empty()
        || text(settings, "UUID")? != uuid
        || text(settings, "Name")? != "juicefs-lab"
        || text(settings, "Storage")? != "s3"
        || text(settings, "Bucket")? != "http://s3:8333/juicefs"
        || text(settings, "Compression")? != "none"
    {
        return Err(invalid(
            "Unexpected filesystem identity or storage settings",
        ));
    }
    Ok(())
}

pub(super) fn plan(root: &Path, fixture_path: &Path, dump_path: &Path) -> io::Result<Value> {
    real_directory(root)?;
    let mut inputs = BTreeMap::new();
    let fixture = parse(&read(root, fixture_path, &mut inputs)?, fixture_path)?;
    let dump = parse(&read(root, dump_path, &mut inputs)?, dump_path)?;
    validate_identity(&dump, &fixture)?;
    let files = limit(&fixture, "files", 1024)? as usize;
    let live_files = limit(&fixture, "live_files", 1024)? as usize;
    let size = limit(&fixture, "payload_bytes", 1_048_576)? as usize;
    let tree = field(&dump, "FSTree")?;
    if text(field(tree, "attr")?, "type")? != "directory" {
        return Err(invalid("Expected the native filesystem root directory"));
    }
    let roots = field(tree, "entries")?
        .as_object()
        .ok_or_else(|| invalid("Invalid native root entries"))?;
    let runs = field(&fixture, "runs")?
        .as_array()
        .ok_or_else(|| invalid("Invalid runs"))?;
    let payload_bytes = if runs.is_empty() {
        0
    } else {
        (files as u64 + (runs.len() - 1) as u64 * live_files as u64) * size as u64
    };
    if payload_bytes > 536_870_912 {
        return Err(invalid("Audit corpus exceeds the 512 MiB fixture budget"));
    }
    let mut seen = HashSet::new();
    let mut required = Vec::new();
    let mut ambiguous = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let run = run
            .as_str()
            .filter(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| invalid("Invalid publication run ID"))?;
        if !seen.insert(run) {
            return Err(invalid("Repeated publication run ID"));
        }
        let path = Path::new("journals").join(format!("{run}.jsonl"));
        let count = if index == 0 { files } else { live_files };
        let attempts = journal(&read(root, &path, &mut inputs)?, run, count, size)?;
        let entries = roots
            .get(run)
            .and_then(|entry| entry["entries"].as_object())
            .ok_or_else(|| invalid(format!("Missing file entries for {run}")))?;
        let mut matched = 0;
        for (sequence, attempt) in attempts.iter().enumerate() {
            let name = sequence.to_string();
            let final_entry = entries.get(&name);
            let staging_name = format!(".{sequence}.tmp");
            let staging_entry = entries.get(&staging_name);
            if attempt.acknowledged == Some(true) {
                let entry = final_entry
                    .filter(|_| staging_entry.is_none())
                    .ok_or_else(|| {
                        invalid(format!(
                            "ACK absent or duplicated in native metadata for {run}:{sequence}"
                        ))
                    })?;
                if file_length(entry)? != size as u64 {
                    return Err(invalid(format!("ACK length differs for {run}:{sequence}")));
                }
                required.push(object(entry, size as u64, &attempt.body_hash)?);
                matched += 1;
                continue;
            }
            let mut state = json!({"run": run, "sequence": sequence, "present": []});
            let mut body = None;
            let present = match (final_entry, staging_entry) {
                (Some(_), Some(_)) => {
                    return Err(invalid(format!(
                        "Both staging and final names for {run}:{sequence}"
                    )));
                }
                (Some(entry), None) => Some((name, entry)),
                (None, Some(entry)) => Some((staging_name, entry)),
                (None, None) => None,
            };
            if let Some((name, entry)) = present {
                let length = file_length(entry)?;
                state["present"] = json!([name]);
                state["bytes"] = json!(length);
                if length == size as u64 {
                    body = Some(object(entry, length, &attempt.body_hash)?);
                } else if length == 0 {
                    state["complete_body"] = json!(false);
                    state["observed_state"] = json!("empty unacknowledged file");
                } else {
                    return Err(invalid(format!(
                        "Nonempty partial ambiguous file for {run}:{sequence}"
                    )));
                }
                matched += 1;
            }
            ambiguous.push(json!({"state": state, "body": body}));
        }
        if matched != entries.len() {
            return Err(invalid(format!("Unexpected namespace entry for {run}")));
        }
    }
    Ok(json!({"inputs": inputs, "required": required, "ambiguous": ambiguous}))
}
