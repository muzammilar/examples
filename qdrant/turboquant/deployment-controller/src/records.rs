use crate::{NativeResult, state};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub fn now() -> NativeResult<chrono::DateTime<chrono::Utc>> {
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    chrono::DateTime::from_timestamp(time.as_secs() as i64, time.subsec_nanos())
        .ok_or_else(|| "Invalid wall clock".into())
}

pub fn read(path: &Path) -> NativeResult<Vec<u8>> {
    state::real_tree(path.parent().ok_or("Missing evidence parent")?, false)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
        return Err("Invalid or oversized evidence file".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(metadata.len())
        .read_to_end(&mut bytes)?;
    let after = fs::symlink_metadata(path)?;
    if after.file_type().is_symlink()
        || after.dev() != metadata.dev()
        || after.ino() != metadata.ino()
        || after.len() < metadata.len()
        || bytes.len() as u64 != metadata.len()
    {
        return Err("Evidence pathname or captured length changed".into());
    }
    Ok(bytes)
}

pub fn digest(path: &Path) -> NativeResult<String> {
    Ok(format!("{:x}", Sha256::digest(read(path)?)))
}
pub fn load(path: &Path) -> NativeResult<Value> {
    Ok(serde_json::from_slice(&read(path)?)?)
}
pub fn present(path: &Path) -> NativeResult<bool> {
    state::real_tree(path.parent().ok_or("Missing entry parent")?, false)?;
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Publish without replacing an earlier attempt, including a failed attempt.
pub fn save(path: &Path, value: &Value) -> NativeResult<()> {
    let parent = path.parent().ok_or("Missing output parent")?;
    state::real_tree(parent, false)?;
    let temporary = parent.join(format!(".receipt-{}", state::unique_name()?));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let outcome = (|| -> NativeResult<()> {
        serde_json::to_writer_pretty(&mut file, value)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::hard_link(&temporary, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let cleanup = fs::remove_file(temporary);
    outcome?;
    cleanup?;
    Ok(())
}

/// Advance only a small controller-owned marker; immutable reports use `save`.
pub fn replace(path: &Path, before: &Value, after: &Value) -> NativeResult<()> {
    if load(path)? != *before {
        return Err("Controller marker changed".into());
    }
    let parent = path.parent().ok_or("Missing marker parent")?;
    let temporary = parent.join(format!(".marker-{}", state::unique_name()?));
    save(&temporary, after)?;
    if load(path)? != *before {
        return Err("Controller marker changed before publication".into());
    }
    fs::rename(temporary, path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn remove(path: &Path, expected: &Value) -> NativeResult<()> {
    if load(path)? != *expected {
        return Err("Controller marker changed before removal".into());
    }
    fs::remove_file(path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

pub fn remote_fence(root: &Path, case: &str, error: &str) -> NativeResult<()> {
    let path = root.join("results/controller-remote-unresolved.json");
    match fs::symlink_metadata(&path) {
        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => save(
            &path,
            &serde_json::json!({"case":case,"error":error,"authority":"Remote actor closure is unresolved. Preserve its invocation receipts and captures; manual diagnosis is required before mutation."}),
        ),
        _ => Ok(()),
    }
}

pub fn source(root: &Path) -> NativeResult<String> {
    let source = root.join("deployment-controller");
    let mut hash = Sha256::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/records.rs",
        "src/transport.rs",
        "src/workflow.rs",
        "src/actors.rs",
        "src/oracles.rs",
        "src/storage.rs",
        "src/projected.rs",
        "source-links/process.rs",
        "source-links/state.rs",
    ] {
        let path = source.join(name);
        let path = if let Some(module) = name.strip_prefix("source-links/") {
            state::real_tree(path.parent().unwrap(), false)?;
            let expected = format!(
                "../../../../greptimedb/docker-compose-cluster/deployment-controller/src/{module}"
            );
            if fs::read_link(&path)? != Path::new(&expected) {
                return Err("Unexpected process source link".into());
            }
            let expected = root.parent().unwrap().parent().unwrap().join(format!(
                "greptimedb/docker-compose-cluster/deployment-controller/src/{module}"
            ));
            if path.canonicalize()? != expected {
                return Err("Process source escaped checkout".into());
            }
            expected
        } else {
            path
        };
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(read(&path)?);
        hash.update([0]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn publication_does_not_replace_a_failed_result() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("result.json");
        save(&path, &json!({"passed": false})).unwrap();
        assert!(save(&path, &json!({"passed": true})).is_err());
        assert_eq!(load(&path).unwrap(), json!({"passed": false}));
    }
    #[test]
    fn shared_supervision_is_materialized_without_a_symlink_or_writeback() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (name, mode) in [
            ("process", env!("SUPERVISION_PROCESS_MATERIALIZATION")),
            ("state", env!("SUPERVISION_STATE_MATERIALIZATION")),
        ] {
            let source = root
                .join(format!("source-links/{name}.rs"))
                .canonicalize()
                .unwrap();
            let generated = Path::new(env!("OUT_DIR")).join(format!("{name}.rs"));
            let metadata = fs::symlink_metadata(&generated).unwrap();
            assert!(metadata.is_file() && !metadata.file_type().is_symlink());
            assert_eq!(fs::read(&source).unwrap(), fs::read(&generated).unwrap());
            match mode {
                "hardlink" => {
                    let original = fs::metadata(source).unwrap();
                    assert_eq!(
                        (metadata.dev(), metadata.ino()),
                        (original.dev(), original.ino())
                    );
                }
                "copy" => (),
                _ => panic!("Unknown materialization mode"),
            }
        }
    }
}
