//! Read bounded snapshots of live progress and hash the final stopped histories.

use super::{Result, Stamp, invalid, load, parse, regular, text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

const SIGNALS: [&str; 3] = ["metrics", "logs", "traces"];
const LINE_LIMIT: u64 = 1024 * 1024;

fn owned(root: &Path, requested: &Path) -> Result<PathBuf> {
    let base = root.join("results");
    let relative = requested.strip_prefix(&base).map_err(io::Error::other)?;
    if relative.as_os_str().is_empty() || !regular(&base, true)? {
        return Err(invalid("Expected an owned case results directory"));
    }
    let mut directory = base;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(invalid("Invalid case directory"));
        };
        directory.push(name);
        if !regular(&directory, true)? {
            return Err(invalid("Missing case directory"));
        }
    }
    Ok(directory)
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    right.is_file() && left.dev() == right.dev() && left.ino() == right.ino()
}

pub(super) fn stable(path: &Path, before: &Metadata, allow_appends: bool) -> Result<()> {
    let after = fs::symlink_metadata(path)?;
    if !same_file(before, &after)
        || after.len() < before.len()
        || !allow_appends
            && (
                after.len(),
                after.mtime(),
                after.mtime_nsec(),
                after.ctime(),
                after.ctime_nsec(),
            ) != (
                before.len(),
                before.mtime(),
                before.mtime_nsec(),
                before.ctime(),
                before.ctime_nsec(),
            )
    {
        return Err(invalid(format!(
            "Witness changed during read: {}",
            path.display()
        )));
    }
    Ok(())
}

pub(super) fn open(path: &Path) -> Result<(File, Metadata)> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() {
        return Err(invalid("Expected a regular witness file"));
    }
    let file = File::open(path)?;
    if !same_file(&before, &file.metadata()?) {
        return Err(invalid("Witness replaced before read"));
    }
    Ok((file, before))
}

pub(super) fn ready(root: &Path, requested: &Path, cutoff: &str) -> Result<bool> {
    let directory = owned(root, requested)?.join("reader");
    let path = directory.join("reads.jsonl");
    if !regular(&directory, true)? || !regular(&path, false)? {
        return Ok(false);
    }
    let cutoff = if cutoff.is_empty() {
        None
    } else {
        Some(
            Stamp::parse_from_rfc3339(cutoff)
                .map_err(io::Error::other)?
                .timestamp_micros(),
        )
    };
    let (file, before) = open(&path)?;
    let mut reader = BufReader::new((&file).take(before.len()));
    let mut coverage = [[false; 2]; SIGNALS.len()];
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(LINE_LIMIT + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() as u64 > LINE_LIMIT {
            return Err(invalid("Reader record exceeds 1 MiB"));
        }
        let Some(record) = line.strip_suffix(b"\n") else {
            // The live writer can be partway through its final record.
            break;
        };
        if record.is_empty() {
            continue;
        }
        let row = parse(&path, record)?;
        let signal = text(&row, "signal")?;
        let kind = text(&row, "kind")?;
        if text(&row, "result")? != "visible" {
            continue;
        }
        let Some(index) = SIGNALS.iter().position(|&known| known == signal) else {
            continue;
        };
        match kind {
            "old" => coverage[index][0] = true,
            "recent" => {
                let fresh = match cutoff {
                    Some(ns) => {
                        Stamp::parse_from_rfc3339(text(&row, "ack_completed_at")?)
                            .map_err(io::Error::other)?
                            .timestamp_micros()
                            > ns
                    }
                    None => true,
                };
                coverage[index][1] |= fresh;
            }
            _ => {}
        }
    }
    stable(&path, &before, true)?;
    Ok(coverage.iter().all(|row| row[0] && row[1]))
}

pub(super) fn fence(root: &Path, requested: &Path) -> Result<Value> {
    let directory = owned(root, requested)?;
    let mut hashes = BTreeMap::new();
    for signal in SIGNALS {
        let signal_path = directory.join(signal);
        if !regular(&signal_path, true)? {
            return Err(invalid("Missing signal witness directory"));
        }
        let path = signal_path.join("requests.jsonl");
        let (file, before) = open(&path)?;
        let mut raw = file.take(before.len());
        let mut digest = Sha256::new();
        if io::copy(&mut raw, &mut digest)? != before.len() {
            return Err(invalid("Incomplete signal witness read"));
        }
        stable(&path, &before, false)?;
        hashes.insert(signal, format!("{:x}", digest.finalize()));
    }
    let hashes = json!(hashes);
    let proof = directory.join("fenced.json");
    let exists = regular(&proof, false)?;
    if exists {
        let saved = load(&proof)?;
        if saved["actors_stopped"].as_bool() != Some(true) || saved["histories"] != hashes {
            return Err(invalid(
                "Previously fenced histories changed or actors were not stopped",
            ));
        }
    }
    Ok(json!({"histories": hashes, "existing": exists}))
}
