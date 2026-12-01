//! Read-only native recovery barriers and captured all-copy placement proof.
use crate::{Result, array, field, integer, invalid};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

fn object(value: &Value) -> Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| invalid("Expected native object"))
}
fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Expected native identity string"))
}
fn count(value: &Value, key: &str) -> Result<u64> {
    integer(field(value, key)?)
}
fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
}
fn peer_set(peers: &Value) -> Result<BTreeSet<String>> {
    let values = array(peers)?;
    let mut set = BTreeSet::new();
    for value in values {
        let id = text(value)?.split('@').next().unwrap();
        if !digest(id) || !set.insert(id.to_owned()) {
            return Err(invalid("Duplicate/invalid native peer"));
        }
    }
    if set.len() != 9 {
        return Err(invalid("Expected nine fixture peers"));
    }
    Ok(set)
}
fn health(values: &Value) -> Result<bool> {
    let values = object(values)?;
    if values.keys().cloned().collect::<BTreeSet<_>>()
        != (0..9).map(|i| format!("garage{i}")).collect()
    {
        return Err(invalid("Missing/unexpected native health node"));
    }
    let mut ready = true;
    for value in values.values() {
        ready &= text(field(value, "status")?)? == "healthy";
        for (name, wanted) in [
            ("storageNodes", 9),
            ("storageNodesUp", 9),
            ("partitionsAllOk", 256),
            ("partitionsQuorum", 256),
        ] {
            ready &= count(value, name)? == wanted;
        }
    }
    Ok(ready)
}
fn idle(stats: &Value, workers: &Value, include_block_errors: bool) -> Result<bool> {
    let tables = array(field(stats, "tableStats")?)?;
    if tables.is_empty() {
        return Err(invalid("Native table statistics unavailable"));
    }
    let mut names = BTreeSet::new();
    let mut required = BTreeSet::new();
    let mut ready = true;
    for table in tables {
        let name = text(field(table, "tableName")?)?;
        if !names.insert(name) {
            return Err(invalid("Duplicate native table statistics"));
        }
        let merkle = count(table, "merkleQueueLen")?;
        let insert = count(table, "insertQueueLen")?;
        ready &= merkle == 0 && insert == 0;
        for suffix in [" sync", " Merkle", " queue"] {
            required.insert(format!("{name}{suffix}"));
        }
    }
    let mut indexed = BTreeMap::new();
    for worker in array(workers)? {
        let name = text(field(worker, "name")?)?;
        // Native repair workers may legitimately share names. Required table workers may not.
        if indexed.insert(name, worker).is_some() && required.contains(name) {
            return Err(invalid("Duplicate required native table worker"));
        }
    }
    for name in required {
        let worker = indexed
            .get(name.as_str())
            .ok_or_else(|| invalid("Native table-sync/index worker missing"))?;
        let state = field(worker, "state")?;
        if !state.is_string() && !state.is_object() {
            return Err(invalid("Malformed native worker state"));
        }
        let errors = count(worker, "consecutiveErrors")?;
        ready &= state == "idle" && errors == 0;
    }
    if include_block_errors {
        ready &= count(field(stats, "blockManagerStats")?, "resyncErrors")? == 0;
    }
    Ok(ready)
}
fn success<'a>(response: &'a Value, peers: &BTreeSet<String>) -> Result<&'a Map<String, Value>> {
    if !object(field(response, "error")?)?.is_empty() {
        return Err(invalid("Failed native node inventory"));
    }
    let values = object(field(response, "success")?)?;
    if values.keys().cloned().collect::<BTreeSet<_>>() != *peers {
        return Err(invalid("Missing/failed native node inventory"));
    }
    Ok(values)
}
fn metadata(
    peers: &Value,
    stats: &Value,
    workers: &Value,
    include_block_errors: bool,
) -> Result<bool> {
    let peers = peer_set(peers)?;
    let stats = success(stats, &peers)?;
    let workers = success(workers, &peers)?;
    let mut ready = true;
    for peer in &peers {
        ready &= idle(&stats[peer], &workers[peer], include_block_errors)?;
    }
    Ok(ready)
}

pub(crate) fn stamp(meta: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}
pub(crate) fn unlinked(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if fs::symlink_metadata(p)?.is_symlink() {
            return Err(invalid("Linked native evidence path"));
        }
    }
    Ok(())
}
pub(crate) struct Capture {
    path: PathBuf,
    meta: fs::Metadata,
    pub(crate) value: Value,
    sha: String,
}
impl Capture {
    pub(crate) fn read(path: PathBuf) -> Result<Self> {
        Self::read_limited(path, 512 * 1024 * 1024)
    }
    pub(crate) fn read_limited(path: PathBuf, limit: u64) -> Result<Self> {
        unlinked(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            return Err(invalid("Expected regular native capture"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if stamp(&file.metadata()?) != stamp(&meta) {
            return Err(invalid("Native capture changed before reading"));
        }
        let mut bytes = Vec::new();
        (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(invalid("Oversized native capture"));
        }
        let value = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let result = Self {
            path,
            meta,
            value,
            sha: format!("{:x}", Sha256::digest(&bytes)),
        };
        if stamp(&file.metadata()?) != stamp(&result.meta) {
            return Err(invalid("Native capture changed during reading"));
        }
        result.unchanged()?;
        Ok(result)
    }
    pub(crate) fn unchanged(&self) -> Result<()> {
        unlinked(&self.path)?;
        if stamp(&fs::symlink_metadata(&self.path)?) != stamp(&self.meta) {
            return Err(invalid("Native captures changed during validation"));
        }
        Ok(())
    }
}
fn block(value: &str) -> Result<u8> {
    if !digest(value) {
        return Err(invalid("Expected complete lowercase native block hash"));
    }
    u8::from_str_radix(&value[..2], 16).map_err(|e| invalid(e.to_string()))
}
fn nodes(value: &Value) -> Result<BTreeSet<u64>> {
    let mut result = BTreeSet::new();
    for node in array(value)? {
        let node = integer(node)?;
        if node >= 9 || !result.insert(node) {
            return Err(invalid("Invalid/duplicate native block owner"));
        }
    }
    Ok(result)
}

/// Verify the saved observation, never infer corruption checks from absent raw bodies.
pub fn placement(root: &Path) -> Result<Value> {
    let root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    let mut captures = BTreeMap::new();
    for name in [
        "fixture.json",
        "native-ring.json",
        "physical-baseline.json",
        "block-placement.json",
        "physical-recovery.json",
    ] {
        captures.insert(name, Capture::read(root.join(name))?);
    }
    let fixture = &captures["fixture.json"].value;
    text(field(fixture, "id")?)?;
    peer_set(field(fixture, "peers")?)?;
    let ring = &captures["native-ring.json"].value;
    let version = count(ring, "version")?;
    let owners = array(field(ring, "owners")?)?;
    if owners.len() != 256 {
        return Err(invalid("Expected 256 native partitions"));
    }
    let mut canonical = Vec::new();
    let mut assignments = Vec::new();
    for owner in owners {
        let assigned = nodes(owner)?;
        if assigned.len() != 3
            || assigned.iter().map(|n| n / 3).collect::<BTreeSet<_>>() != BTreeSet::from([0, 1, 2])
        {
            return Err(invalid(
                "Native ring violates configured three-zone placement",
            ));
        }
        let raw = array(owner)?
            .iter()
            .map(integer)
            .collect::<Result<Vec<_>>>()?;
        if raw != assigned.iter().copied().collect::<Vec<_>>() {
            return Err(invalid("Noncanonical native assignment"));
        }
        canonical.push(format!(
            "[{}]",
            raw.iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
        assignments.push(assigned);
    }
    // Match Python json.dumps(sort_keys=True), the original persisted ring seal.
    let canonical = format!(
        "{{\"owners\": [{}], \"version\": {version}}}",
        canonical.join(", ")
    );
    let ring_sha = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    if text(field(ring, "sha256")?)? != ring_sha {
        return Err(invalid("Native ring SHA differs"));
    }
    let mut expected = BTreeSet::new();
    let mut partitions = BTreeSet::new();
    for value in array(&captures["physical-baseline.json"].value)? {
        let value = text(value)?;
        partitions.insert(block(value)?);
        if !expected.insert(value) {
            return Err(invalid("Duplicate required native block"));
        }
    }
    if expected.is_empty() {
        return Err(invalid("No required native blocks"));
    }
    let copies = object(&captures["block-placement.json"].value)?;
    let mut actual = BTreeMap::new();
    let mut verified = 0u64;
    for (hash, value) in copies {
        block(hash)?;
        let owners = nodes(value)?;
        verified = verified
            .checked_add(owners.len() as u64)
            .ok_or_else(|| invalid("Native copy count overflow"))?;
        actual.insert(hash.as_str(), owners);
    }
    let mut missing = Vec::new();
    let mut misplaced = Vec::new();
    for hash in &expected {
        let wanted = &assignments[block(hash)? as usize];
        let empty = BTreeSet::new();
        let found = actual.get(hash).unwrap_or(&empty);
        if !wanted.is_subset(found) {
            missing.push(*hash);
        }
        if !found.is_subset(wanted) {
            misplaced.push(*hash);
        }
    }
    let metrics = json!({"baseline_blocks":expected.len(),"physical_blocks":copies.len(),"verified_copies":verified,"required_native_copies_verified":3*expected.len(),"native_partitions":256,"required_partitions_covered":partitions.len(),"layout_version":version,"ring_sha256":ring_sha});
    let report = &captures["physical-recovery.json"].value;
    for (name, wanted) in object(&metrics)? {
        let actual = field(report, name)?;
        if name == "ring_sha256" {
            if text(actual)? != text(wanted)? {
                return Err(invalid("Physical report has different ring identity"));
            }
        } else if integer(actual)? != integer(wanted)? {
            return Err(invalid(format!(
                "Physical report differs from saved placement: {name}"
            )));
        }
    }
    if !missing.is_empty() || !misplaced.is_empty() {
        return Err(invalid("Failed saved native all-copy audit"));
    }
    for name in [
        "missing_native_replicas",
        "misplaced_live_blocks",
        "corrupt_blocks",
    ] {
        if count(report, name)? != 0 {
            return Err(invalid("Failed saved native all-copy audit"));
        }
    }
    let hashes: BTreeMap<_, _> = captures
        .iter()
        .map(|(name, c)| (*name, c.sha.clone()))
        .collect();
    for capture in captures.values() {
        capture.unchanged()?;
    }
    Ok(
        json!({"metrics":metrics,"missing":missing,"misplaced":misplaced,"captures_sha256":hashes,"physical_report":report,"scope":"saved native ring/copy proof; original corruption verdict retained; no raw block or layout readback"}),
    )
}
pub fn has_placement(root: &Path) -> Result<bool> {
    let mut present = false;
    for name in ["native-ring.json", "block-placement.json"] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => present = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(present)
}
pub fn captures_unchanged(root: &Path, proof: &Value) -> Result<()> {
    let root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    for (name, sha) in object(field(proof, "captures_sha256")?)? {
        if Capture::read(root.join(name))?.sha != text(sha)? {
            return Err(invalid(
                "Native capture bytes changed during report reduction",
            ));
        }
    }
    Ok(())
}
pub fn request(value: &Value) -> Result<Value> {
    let mode = text(field(value, "mode")?)?;
    let result = match mode {
        "health" => health(field(value, "values")?)?,
        "idle" => idle(
            field(value, "stats")?,
            field(value, "workers")?,
            field(value, "include_block_errors")?
                .as_bool()
                .ok_or_else(|| invalid("Expected block-error flag"))?,
        )?,
        "metadata" => metadata(
            field(value, "peers")?,
            field(value, "stats")?,
            field(value, "workers")?,
            field(value, "include_block_errors")?
                .as_bool()
                .ok_or_else(|| invalid("Expected block-error flag"))?,
        )?,
        _ => return Err(invalid("Unknown native recovery request")),
    };
    Ok(json!(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    fn stats() -> Value {
        json!({"tableStats":[{"tableName":"object","merkleQueueLen":0,"insertQueueLen":0}],"blockManagerStats":{"resyncErrors":0,"resyncQueueLen":17}})
    }
    fn workers() -> Value {
        json!([{"name":"object sync","state":"idle","consecutiveErrors":0},{"name":"object Merkle","state":"idle","consecutiveErrors":0},{"name":"object queue","state":"idle","consecutiveErrors":0}])
    }
    #[test]
    fn popped_batches_and_required_workers_are_not_empty_queues() -> Result<()> {
        assert!(idle(&stats(), &workers(), true)?);
        for state in [
            json!("busy"),
            json!({"throttled":{"durationSecs":1}}),
            json!("done"),
        ] {
            let mut w = workers();
            w[0]["state"] = state;
            assert!(!idle(&stats(), &w, true)?);
        }
        let mut missing = workers();
        missing.as_array_mut().unwrap().pop();
        assert!(idle(&stats(), &missing, true).is_err());
        let mut duplicate = workers();
        duplicate.as_array_mut().unwrap().push(workers()[0].clone());
        assert!(idle(&stats(), &duplicate, true).is_err());
        let mut repair = workers();
        for _ in 0..2 {
            repair
                .as_array_mut()
                .unwrap()
                .push(json!({"name":"Block repair worker","state":"done"}));
        }
        assert!(idle(&stats(), &repair, true)?);
        let mut failed = stats();
        failed["blockManagerStats"]["resyncErrors"] = json!(1);
        assert!(!idle(&failed, &workers(), true)?);
        assert!(idle(&failed, &workers(), false)?);
        failed["tableStats"][0]["merkleQueueLen"] = json!(false);
        assert!(idle(&failed, &workers(), false).is_err());
        Ok(())
    }
    #[test]
    fn native_health_checks_all_nine_typed_observations() -> Result<()> {
        let mut healths = Map::new();
        for i in 0..9 {
            healths.insert(format!("garage{i}"),json!({"status":"healthy","storageNodes":9,"storageNodesUp":9,"partitionsAllOk":256,"partitionsQuorum":256}));
        }
        let mut values = Value::Object(healths);
        assert!(health(&values)?);
        values["garage8"]["storageNodesUp"] = json!(8);
        assert!(!health(&values)?);
        values.as_object_mut().unwrap().remove("garage8");
        assert!(health(&values).is_err());
        Ok(())
    }
    #[test]
    fn metadata_requires_the_exact_fixture_roster() -> Result<()> {
        let peers = json!(
            (0..9)
                .map(|i| format!("{i:064x}@garage{i}:3901"))
                .collect::<Vec<_>>()
        );
        let mut s = Map::new();
        let mut w = Map::new();
        for peer in peer_set(&peers)? {
            s.insert(peer.clone(), stats());
            w.insert(peer, workers());
        }
        let stats = json!({"success":s,"error":{}});
        let mut workers = json!({"success":w,"error":{}});
        assert!(metadata(&peers, &stats, &workers, true)?);
        let first = workers["success"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        workers["success"].as_object_mut().unwrap().remove(&first);
        assert!(metadata(&peers, &stats, &workers, true).is_err());
        let mut missing = peers;
        missing.as_array_mut().unwrap().pop();
        assert!(metadata(&missing, &stats, &workers, true).is_err());
        Ok(())
    }
    fn fixture(root: &Path) -> Result<BTreeMap<&'static str, Value>> {
        let owners = vec![json!([0, 3, 6]); 256];
        let canonical = format!(
            "{{\"owners\": [{}], \"version\": 1}}",
            vec!["[0, 3, 6]"; 256].join(", ")
        );
        let sha = format!("{:x}", Sha256::digest(canonical));
        let hash = "00".repeat(32);
        let mut values = BTreeMap::from([
            (
                "fixture.json",
                json!({"id":"fixture","peers":(0..9).map(|i|format!("{i:064x}@garage{i}")).collect::<Vec<_>>() }),
            ),
            (
                "native-ring.json",
                json!({"version":1,"owners":owners,"sha256":sha}),
            ),
            ("physical-baseline.json", json!([hash])),
            ("block-placement.json", json!({hash:[0,3,6]})),
            (
                "physical-recovery.json",
                json!({"baseline_blocks":1,"physical_blocks":1,"verified_copies":3,"required_native_copies_verified":3,"native_partitions":256,"required_partitions_covered":1,"layout_version":1,"ring_sha256":sha,"missing_native_replicas":0,"misplaced_live_blocks":0,"corrupt_blocks":0,"wait_seconds":0.1,"docker_data_free_bytes":123}),
            ),
        ]);
        for (name, value) in &mut values {
            fs::write(root.join(name), value.to_string())?;
        }
        Ok(values)
    }
    #[test]
    fn placement_rejects_same_zone_wrong_owner_and_stale_seals() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let original = fixture(&root)?;
        let proof = placement(&root)?;
        assert_eq!(proof["metrics"]["verified_copies"], 3);
        captures_unchanged(&root, &proof)?;
        fs::write(root.join("fixture.json"), "{}")?;
        assert!(captures_unchanged(&root, &proof).is_err());
        fs::write(
            root.join("fixture.json"),
            original["fixture.json"].to_string(),
        )?;
        for copies in [
            json!({"00".repeat(32):[1,3,6]}),
            json!({"00".repeat(32):[0,3]}),
            json!({"00".repeat(32):[0,0,3,6]}),
        ] {
            fs::write(root.join("block-placement.json"), copies.to_string())?;
            assert!(placement(&root).is_err());
        }
        fs::write(
            root.join("block-placement.json"),
            original["block-placement.json"].to_string(),
        )?;
        for (name, key, value) in [
            ("native-ring.json", "sha256", json!("0".repeat(64))),
            ("physical-recovery.json", "verified_copies", json!(4)),
            ("physical-recovery.json", "corrupt_blocks", json!(1)),
        ] {
            let mut changed = original[name].clone();
            changed[key] = value;
            fs::write(root.join(name), changed.to_string())?;
            assert!(placement(&root).is_err());
            fs::write(root.join(name), original[name].to_string())?;
        }
        fs::remove_file(root.join("physical-recovery.json"))?;
        symlink(
            root.join("missing.json"),
            root.join("physical-recovery.json"),
        )?;
        assert!(placement(&root).is_err());
        Ok(())
    }
}
