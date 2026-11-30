//! Read native JSON slot declarations and hash opaque immutable part files.
//! Native RustFS retains all metadata, erasure-coding and inline decoding duties.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
pub mod health;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const SOURCE_SHA256: &str = env!("AUDIT_SOURCE_SHA256");
type Parts = BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>;
fn require(condition: bool, message: &str) -> Result<()> {
    if !condition {
        return Err(message.into());
    }
    Ok(())
}
fn safe(path: &Path) -> Result<()> {
    let mut parent = PathBuf::new();
    for part in path.components() {
        require(
            !matches!(part, Component::ParentDir),
            "parent traversal in audit path",
        )?;
        parent.push(part);
        match fs::symlink_metadata(&parent) {
            Ok(meta) => require(!meta.file_type().is_symlink(), "symlink in physical audit")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn regular(path: &Path) -> Result<File> {
    safe(path)?;
    require(
        fs::metadata(path)?.is_file(),
        "non-regular physical evidence",
    )?;
    Ok(File::open(path)?)
}
fn read_json(path: &Path) -> Result<Value> {
    let mut data = Vec::new();
    regular(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    require(data.len() <= 1024 * 1024, "native format exceeds1MiB")?;
    Ok(serde_json::from_slice(&data)?)
}
fn nonempty(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "empty native identity".into())
}
pub fn formats(root: &Path) -> Result<Value> {
    let values = (0..4)
        .map(|i| {
            read_json(
                &root
                    .join(i.to_string())
                    .join("disk0/.rustfs.sys/format.json"),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let first = &values[0];
    let sets = first["xl"]["sets"]
        .as_array()
        .ok_or("missing native sets")?;
    require(sets.len() == 1, "expected one native set")?;
    let ids = sets[0].as_array().ok_or("invalid native set")?;
    require(ids.len() == 4, "expected four native slots")?;
    let slots = ids.iter().map(nonempty).collect::<Result<BTreeSet<_>>>()?;
    require(
        slots.len() == 4,
        "native formats disagree or disk occupies wrong persisted slot",
    )?;
    let deployment = nonempty(&first["id"])?;
    let mut disks = BTreeMap::new();
    for (i, value) in values.iter().enumerate() {
        require(
            value["version"] == "1"
                && value["format"] == "xl"
                && value["xl"]["version"] == "3"
                && value["xl"]["distributionAlgo"] == "SIPMOD+PARITY",
            "unsupported pinned native format",
        )?;
        require(
            value["id"] == first["id"]
                && value["xl"]["sets"] == first["xl"]["sets"]
                && value["xl"]["this"] == ids[i],
            "native formats disagree or disk occupies wrong persisted slot",
        )?;
        disks.insert(format!("rustfs{i}"), value["xl"]["this"].clone());
    }
    Ok(json!({"deployment": deployment, "disks": disks}))
}
fn object(root: &Path, key: &str, node: usize) -> Result<PathBuf> {
    require(
        node < 4
            && !key.is_empty()
            && !key.starts_with('/')
            && key
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != ".."),
        "invalid witnessed object path",
    )?;
    let path = root
        .join(node.to_string())
        .join("disk0/lab-objects")
        .join(key);
    safe(&path)?;
    Ok(path)
}
#[derive(Debug)]
struct PartReplaced;
impl std::fmt::Display for PartReplaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "part replaced/unlinked/changed during hashing")
    }
}
impl std::error::Error for PartReplaced {}
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}
// The pathname must still name the descriptor's exact version after hashing.
fn hash_part(path: &Path, after_read: impl FnOnce()) -> Result<String> {
    let mut file = regular(path).map_err(|error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            Box::new(PartReplaced) as Box<dyn std::error::Error + Send + Sync>
        } else {
            error
        }
    })?;
    let before = file.metadata()?;
    let mut hash = Sha256::new();
    let mut data = [0u8; 65536];
    loop {
        let n = file.read(&mut data)?;
        if n == 0 {
            break;
        }
        hash.update(&data[..n]);
    }
    after_read();
    let after = file.metadata()?;
    let named = fs::symlink_metadata(path).map_err(|_| PartReplaced)?;
    if !named.is_file()
        || safe(path).is_err()
        || !same_file(&before, &after)
        || !same_file(&after, &named)
    {
        return Err(PartReplaced.into());
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn pending_parts<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.downcast_ref::<PartReplaced>().is_some() => Ok(None),
        Err(error) => Err(error),
    }
}
fn mandatory_large_coverage(keys: &BTreeSet<String>, parts: &Parts) -> Result<()> {
    for key in keys.iter().filter(|key| key.starts_with("data/large/")) {
        let slots = parts
            .get(key)
            .ok_or("mandatory large object is absent from physical golden")?;
        require(
            slots.len() == 4
                && (0..4).all(|i| {
                    slots
                        .get(&i.to_string())
                        .is_some_and(|parts| !parts.is_empty())
                }),
            "mandatory large object lacks four out-of-line slot fingerprints",
        )?;
    }
    Ok(())
}
fn walk(root: &Path, directory: &Path, parts: &mut BTreeMap<String, String>) -> Result<()> {
    safe(directory)?;
    if !directory.exists() {
        return Ok(());
    }
    require(
        directory.is_dir(),
        "physical object path is not a directory",
    )?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        require(!kind.is_symlink(), "symlink in physical audit")?;
        if kind.is_dir() {
            walk(root, &entry.path(), parts)?;
        } else {
            require(kind.is_file(), "special file in physical audit")?;
            let name = entry.file_name();
            let name = name.to_str().ok_or("non-UTF8 native part name")?;
            if name
                .strip_prefix("part.")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            {
                let relative = entry
                    .path()
                    .strip_prefix(root)?
                    .to_str()
                    .ok_or("non-UTF8 native part path")?
                    .to_owned();
                parts.insert(relative, hash_part(&entry.path(), || {})?);
            }
        }
    }
    Ok(())
}
pub fn files(root: &Path, key: &str, node: usize) -> Result<BTreeMap<String, String>> {
    let path = object(root, key, node)?;
    let mut result = BTreeMap::new();
    walk(&path, &path, &mut result)?;
    Ok(result)
}
pub fn fingerprints(root: &Path, keys: &BTreeSet<String>) -> Result<Parts> {
    let mut result = BTreeMap::new();
    for key in keys {
        object(root, key, 0)?;
        if key.starts_with("cases/") {
            continue;
        }
        let parts = (0..4)
            .map(|i| Ok((i.to_string(), files(root, key, i)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        if parts.values().any(|p| !p.is_empty()) {
            result.insert(key.clone(), parts);
        }
    }
    Ok(result)
}
pub fn missing_metadata(root: &Path, keys: &BTreeSet<String>) -> Result<Vec<(String, usize)>> {
    let mut missing = Vec::new();
    for key in keys {
        for i in 0..4 {
            let path = object(root, key, i)?.join("xl.meta");
            safe(&path)?;
            match fs::symlink_metadata(&path) {
                Ok(meta) => require(meta.is_file(), "non-regular native metadata")?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    missing.push((key.clone(), i))
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(missing)
}
fn keys(value: &Value) -> Result<BTreeSet<String>> {
    let values: Vec<String> = serde_json::from_value(value.clone())?;

    let result = values.iter().cloned().collect::<BTreeSet<_>>();
    require(result.len() == values.len(), "duplicate audit key")?;
    Ok(result)
}
pub fn dispatch(mode: &str, root: &Path, request: &Value) -> Result<Value> {
    safe(root)?;
    match mode {
        "formats" => formats(root),
        "files" => Ok(json!(files(
            root,
            request["key"].as_str().ok_or("missing key")?,
            request["node"]
                .as_u64()
                .filter(|n| *n < 4)
                .ok_or("invalid node")? as usize
        )?)),
        "fingerprints" => Ok(json!(fingerprints(root, &keys(&request["keys"])?)?)),
        "missing-metadata" => Ok(json!(missing_metadata(root, &keys(&request["keys"])?)?)),
        "snapshot" | "evaluate" => {
            let required = keys(&request["keys"])?;
            require(!required.is_empty(), "no external ACK keys to audit")?;
            let identity = formats(root)?;
            require(
                identity == request["membership"],
                "read-only persisted slots differ from live native inventory",
            )?;
            let missing = missing_metadata(root, &required)?;
            if mode == "snapshot" {
                require(missing.is_empty(), "pre-fault metadata copy missing")?;
                let parts = fingerprints(root, &required)?;
                mandatory_large_coverage(&required, &parts)?;
                return Ok(
                    json!({"native-formats":identity, "physical-baseline":{"deployment":identity["deployment"], "parts":parts}}),
                );
            }
            let baseline = &request["baseline"];
            require(
                baseline["deployment"] == identity["deployment"],
                "physical golden belongs to another native deployment",
            )?;
            let expected: Parts = serde_json::from_value(baseline["parts"].clone())?;
            mandatory_large_coverage(&required, &expected)?;
            let mut actual = Parts::new();
            for key in expected.keys() {
                if let Some(parts) =
                    pending_parts(fingerprints(root, &BTreeSet::from([key.clone()])))?
                {
                    actual.extend(parts);
                }
            }
            let changed = expected
                .iter()
                .filter(|(key, value)| actual.get(*key) != Some(*value))
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            Ok(
                json!({"native-formats":identity, "missing_metadata":missing, "changed_payload_keys":changed, "retained_immutable_payload_files":expected.values().flat_map(|slots| slots.values()).map(|parts| parts.len()).sum::<usize>()}),
            )
        }
        _ => Err("unknown physical audit mode".into()),
    }
}

#[cfg(test)]
mod race_tests {
    use super::*;
    #[test]
    fn replacement_and_unlink_after_read_fail_snapshot_and_remain_pending_for_wait() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("rustfs-audit-race-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("part.1");
        fs::write(&path, b"original").unwrap();
        let result = hash_part(&path, || {
            fs::rename(&path, root.join("old")).unwrap();
            fs::write(&path, b"replaced").unwrap();
        });
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .downcast_ref::<PartReplaced>()
                .is_some()
        );
        assert!(pending_parts(result).unwrap().is_none());
        let result = hash_part(&path, || fs::remove_file(&path).unwrap());
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .downcast_ref::<PartReplaced>()
                .is_some()
        );
        assert!(pending_parts(result).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn supported_million_object_cohort_is_not_capped_at_one_hundred_thousand() {
        let values = (0..1_001_028)
            .map(|n| Value::String(format!("data/small/{n:08}")))
            .collect::<Vec<_>>();
        assert_eq!(keys(&Value::Array(values)).unwrap().len(), 1_001_028);
    }
}
