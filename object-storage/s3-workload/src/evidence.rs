use crate::{Result, require};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Preserve arbitrary additional witness fields, including multipart_part_size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub key: String,
    pub size: u64,
    pub sha256: String,
    pub version: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
pub fn sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 1024 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn load<T: serde::de::DeserializeOwned>(root: &Path, name: &str) -> Result<Option<T>> {
    match fs::read(root.join(format!("{name}.json"))) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub(crate) fn unique_name() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
/// Atomic, fsynced replacement. Failed writes retain their temporary evidence.
pub fn save(root: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    require(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid evidence name",
    )?;
    fs::create_dir_all(root)?;
    let temporary = root.join(format!(".{}.tmp", unique_name()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temporary, root.join(format!("{name}.json")))?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}
const OWNED: &[&str] = &[
    "manifest",
    "cases-manifest",
    "benchmark-manifest",
    "benchmark-attempts",
    "proxy-audit",
    "benchmark",
    "benchmark-failures",
    "seed",
    "correctness",
    "fault-history",
    "cleanup",
    "physical-baseline",
    "physical-recovery",
    "replica-byte-audit",
    "metadata-audit",
    "volume-placement",
    "resource-limits",
    "heal-start",
    "heal-status",
    "native-audit",
];
/// Call only after verifying the independently owned namespace is empty.
pub fn archive_oracles(root: &Path, extra: &[String]) -> Result<Option<PathBuf>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if (file_type.is_file()
            && path.extension().is_some_and(|s| s == "json")
            && (OWNED.contains(&stem) || extra.iter().any(|s| s == stem)))
            || (file_type.is_dir() && (name.starts_with("fault-") || name == "publication-history"))
        {
            entries.push(path);
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let previous = root.join("previous-runs");
    require(
        !fs::symlink_metadata(&previous).is_ok_and(|m| m.file_type().is_symlink()),
        "refusing symlinked evidence archive",
    )?;
    let archive = previous.join(unique_name());
    fs::create_dir_all(&archive)?;
    fs::File::open(&previous)?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    for path in entries {
        fs::rename(
            &path,
            archive.join(path.file_name().ok_or("missing filename")?),
        )?;
    }
    fs::File::open(&archive)?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    Ok(Some(archive))
}

fn merge_record(entries: &mut BTreeMap<String, Record>, record: Record) -> Result<()> {
    match entries.entry(record.key.clone()) {
        Entry::Vacant(entry) => {
            entry.insert(record);
            Ok(())
        }
        Entry::Occupied(entry) if entry.get() == &record => Ok(()),
        Entry::Occupied(entry) => {
            Err(format!("conflicting evidence for key {:?}", entry.key()).into())
        }
    }
}

/// Optional attempts remain optional. A benchmark ACK may repeat an identical
/// attempt, but conflicting records cannot provide a clean namespace oracle.
pub fn expected(root: &Path, fault: bool) -> Result<(BTreeMap<String, Record>, BTreeSet<String>)> {
    let completed = crate::publication::require_complete(root)?;
    let mut entries = BTreeMap::new();
    for name in ["manifest", "cases-manifest", "benchmark-manifest"] {
        for record in load::<Vec<Record>>(root, name)?.unwrap_or_default() {
            if let Some(run_id) = record.extra.get("publication_run_id") {
                require(
                    run_id.as_str().is_some_and(|id| completed.contains(id)),
                    "manifest publication history is missing or incomplete",
                )?;
            }
            merge_record(&mut entries, record)?;
        }
    }
    let mut required = entries.keys().cloned().collect::<BTreeSet<_>>();
    for record in load::<Vec<Record>>(root, "benchmark-attempts")?.unwrap_or_default() {
        merge_record(&mut entries, record)?;
    }
    #[derive(Deserialize)]
    struct History {
        object: Record,
        acked: bool,
    }
    for item in load::<Vec<History>>(root, "fault-history")?.unwrap_or_default() {
        if item.acked {
            required.insert(item.object.key.clone());
        }
        merge_record(&mut entries, item.object)?;
    }
    if fault {
        for line in fs::read_to_string(root.join("churn.jsonl"))?.lines() {
            let value: Value = serde_json::from_str(line)?;
            match value["stage"].as_str() {
                Some("attempt") => {
                    let record: Record = serde_json::from_value(value["object"].clone())?;
                    merge_record(&mut entries, record)?;
                }
                Some("ack") => {
                    required.insert(value["key"].as_str().ok_or("ACK lacks key")?.to_owned());
                }
                _ => (),
            }
        }
    }
    require(
        required.iter().all(|key| entries.contains_key(key)),
        "ACK lacks witnessed attempt",
    )?;
    Ok((entries, required))
}
