use crate::{Result, expected, load, require, save, sha256, workload};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn physical_path(path: &Path) -> Result<()> {
    let mut parent = PathBuf::new();
    for component in path.components() {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) => require(
                !metadata.file_type().is_symlink(),
                format!("symlink in physical audit: {}", parent.display()),
            )?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn walk(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    physical_path(path)?;
    if !path.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        // Do not follow a mounted disk's symlinks outside the audit scope.
        require(
            !kind.is_symlink(),
            format!("symlink in physical audit: {}", entry.path().display()),
        )?;
        if kind.is_dir() {
            walk(&entry.path(), files)?;
        } else if kind.is_file() {
            files.push(entry.path());
        }
    }
    Ok(())
}
fn safe_key(key: &str) -> Result<()> {
    require(
        !key.is_empty()
            && !key.starts_with('/')
            && key
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != ".."),
        "unsafe physical object key",
    )
}
pub fn rustfs_audit(root: &Path, disks: &Path, snapshot: bool) -> Result<Value> {
    let (_, required) = expected(root, root.join("churn.jsonl").exists())?;
    let mut parts = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut missing = Vec::new();
    for key in &required {
        safe_key(key)?;
        for disk in 0..4 {
            let path = disks.join(disk.to_string()).join("lab-objects").join(key);
            require(
                !fs::symlink_metadata(disks.join(disk.to_string()))
                    .is_ok_and(|m| m.file_type().is_symlink()),
                "symlink disk root",
            )?;
            physical_path(&path.join("xl.meta"))?;
            if !path.join("xl.meta").is_file() {
                missing.push((key.clone(), disk));
            }
            if disk == 0 {
                let mut files = Vec::new();
                walk(&path, &mut files)?;
                let mut hashes = BTreeMap::new();
                for file in files {
                    let name = file
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or("non-UTF8 shard name")?;
                    if name
                        .strip_prefix("part.")
                        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    {
                        hashes.insert(
                            file.strip_prefix(&path)?
                                .to_str()
                                .ok_or("non-UTF8 shard path")?
                                .replace('\\', "/"),
                            sha256(&file)?,
                        );
                    }
                }
                parts.insert(key.clone(), hashes);
            }
        }
    }
    require(
        missing.is_empty(),
        format!(
            "{} missing physical object metadata copies: {:?}",
            missing.len(),
            missing.iter().take(5).collect::<Vec<_>>()
        ),
    )?;
    if snapshot {
        save(root, "physical-baseline", &parts)?;
        return Ok(json!({"snapshot_objects": parts.len()}));
    }
    let baseline: BTreeMap<String, BTreeMap<String, String>> =
        load(root, "physical-baseline")?.ok_or("missing physical baseline")?;
    let different = baseline
        .iter()
        .filter(|(key, hashes)| parts.get(*key) != Some(*hashes))
        .map(|(key, _)| key)
        .collect::<Vec<_>>();
    require(
        different.is_empty(),
        format!(
            "reconstructed raw shard fingerprints differ: {:?}",
            different.iter().take(5).collect::<Vec<_>>()
        ),
    )?;
    let report = json!({"objects": required.len(), "physical_metadata_copies": 4 * required.len(), "baseline_shard_fingerprints": baseline.values().map(|v| v.len()).sum::<usize>(), "missing_shards": 0, "changed_shard_fingerprints": 0});
    save(root, "physical-recovery", &report)?;
    Ok(report)
}

pub fn garage_audit(root: &Path, disks: &Path, snapshot: bool) -> Result<Value> {
    use blake2::Blake2b512;
    let digest = |data: &[u8]| format!("{:x}", Blake2b512::digest(data))[..64].to_owned();
    if snapshot {
        let (entries, required) = expected(root, root.join("churn.jsonl").exists())?;
        let mut blocks = BTreeSet::new();
        for key in required {
            let value = &entries[&key];
            let source_key = if key == "cases/copy" {
                "cases/overwrite"
            } else {
                &key
            };
            let size: usize = value.size.try_into()?;
            require(
                size <= 768 * 1024 * 1024,
                "physical audit body exceeds bounded memory budget",
            )?;
            let data = workload::body(source_key, size, value.version);
            let part_size = if key == "cases/multipart" {
                8 * 1024 * 1024
            } else {
                size.max(1)
            };
            for part in data.chunks(part_size) {
                for block in part.chunks(1_000_000) {
                    blocks.insert(digest(block));
                }
            }
        }
        save(root, "physical-baseline", &blocks)?;
        return Ok(json!({"snapshot_blocks": blocks.len()}));
    }
    let expected: BTreeSet<String> =
        load(root, "physical-baseline")?.ok_or("missing physical baseline")?;
    let started = Instant::now();
    loop {
        let mut copies = BTreeMap::<String, Vec<usize>>::new();
        let mut corrupt = Vec::new();
        for node in 0..9 {
            let mut files = Vec::new();
            walk(&disks.join(node.to_string()), &mut files)?;
            for path in files {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or("invalid block filename")?;
                if name.len() != 64
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    continue;
                }
                let mut hash = Blake2b512::new();
                let mut file = fs::File::open(&path)?;
                let mut buffer = [0; 1024 * 1024];
                loop {
                    let size = file.read(&mut buffer)?;
                    if size == 0 {
                        break;
                    }
                    hash.update(&buffer[..size]);
                }
                if &format!("{:x}", hash.finalize())[..64] != name {
                    corrupt.push(path.display().to_string());
                }
                copies.entry(name.to_owned()).or_default().push(node);
            }
        }
        let incomplete = expected
            .iter()
            .filter(|hash| {
                copies
                    .get(*hash)
                    .map(|nodes| nodes.iter().map(|n| n / 3).collect::<BTreeSet<_>>().len())
                    != Some(3)
            })
            .count();
        if corrupt.is_empty() && incomplete == 0 {
            let report = json!({"baseline_blocks": expected.len(), "physical_blocks": copies.len(), "verified_copies": copies.values().map(|v| v.len()).sum::<usize>(), "missing_zone_replicas":0, "corrupt_blocks":0, "wait_seconds":started.elapsed().as_secs_f64()});
            save(root, "physical-recovery", &report)?;
            return Ok(report);
        }
        require(
            started.elapsed() <= Duration::from_secs(1200),
            format!(
                "repair timeout: {incomplete} blocks without three zones, corrupt={:?}",
                corrupt.iter().take(5).collect::<Vec<_>>()
            ),
        )?;
        eprintln!("Waiting for {incomplete} blocks to regain three zones");
        std::thread::sleep(Duration::from_secs(10));
    }
}
