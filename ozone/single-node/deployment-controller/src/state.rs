use crate::Result;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub struct ControllerLock {
    _file: File,
}

impl Drop for ControllerLock {
    fn drop(&mut self) {
        // A concurrent fork may temporarily inherit the open description before
        // exec closes it. Explicit unlock releases ownership even in that window.
        let _ = self._file.unlock();
    }
}

impl ControllerLock {
    pub fn acquire(results: &Path) -> Result<Self> {
        fs::create_dir_all(results)?;
        if results.join("controller-lock").exists() {
            return Err("Legacy controller directory is present; inspect active/stale ownership before removing it".into());
        }
        let path = results.join("controller.lock");
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err("Refuse a symlink as the controller lock".into());
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock()
            .map_err(|error| format!("Another controller owns this example: {error}"))?;
        Ok(Self { _file: file })
    }
}

pub fn unique_name() -> Result<String> {
    Ok(format!(
        "{}-{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

pub fn write_json_once<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if path.exists() {
        let previous: serde_json::Value = read_json(path)?;
        if previous != serde_json::to_value(value)? {
            return Err(format!("Existing receipt differs: {}", path.display()).into());
        }
        return Ok(());
    }
    let mut body = serde_json::to_vec_pretty(value)?;
    body.push(b'\n');
    write_once(path, &body)
}

pub fn write_once(path: &Path, body: &[u8]) -> Result<()> {
    if path.exists() {
        if fs::read(path)? != body {
            return Err(format!("Existing state differs: {}", path.display()).into());
        }
        return Ok(());
    }
    let parent = path.parent().ok_or("State path has no parent")?;
    let temporary = parent.join(format!(".controller-{}", unique_name()?));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    match fs::remove_file(&temporary) {
        Ok(()) => {
            let synced = File::open(parent).and_then(|directory| directory.sync_all());
            if result.is_ok() {
                synced?;
            }
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound && result.is_ok() => {
            return Err(error.into());
        }
        Err(_) => {}
    }
    result
}

pub fn replace_file(path: &Path, body: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("Publication path has no parent")?;
    let temporary = parent.join(format!(".controller-publication-{}", unique_name()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(body)?;
    file.sync_all()?;
    drop(file);
    // A process crash leaves either the previous complete file or this entire
    // replacement. A leftover private temporary never qualifies as publication.
    fs::rename(&temporary, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn witness_hash(directory: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    for name in ["fixture.json", "writer.jsonl"] {
        let mut file = File::open(directory.join(name))?;
        let mut buffer = [0u8; 8192];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
pub fn test_directory(label: &str) -> Result<std::path::PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("Example root")?
        .join(".build/controller-tests")
        .join(format!("{label}-{}", unique_name()?));
    fs::create_dir_all(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_lock_is_exclusive_and_released_when_the_holder_exits() -> Result<()> {
        let directory = test_directory("lock")?;
        let first = ControllerLock::acquire(&directory)?;
        assert!(ControllerLock::acquire(&directory).is_err());
        drop(first);
        drop(ControllerLock::acquire(&directory)?);
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn immutable_receipts_never_replace_existing_state() -> Result<()> {
        let directory = test_directory("receipt")?;
        let path = directory.join("owner.json");
        write_json_once(&path, &serde_json::json!({"id":"original"}))?;
        write_json_once(&path, &serde_json::json!({"id":"original"}))?;
        assert!(write_json_once(&path, &serde_json::json!({"id":"replacement"})).is_err());
        assert_eq!(read_json::<serde_json::Value>(&path)?["id"], "original");
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn teardown_witness_changes_when_acknowledgements_change() -> Result<()> {
        let directory = test_directory("witness")?;
        fs::write(directory.join("fixture.json"), "fixture")?;
        fs::write(directory.join("writer.jsonl"), "ack-1\n")?;
        let old = witness_hash(&directory)?;
        fs::write(directory.join("writer.jsonl"), "ack-1\nack-2\n")?;
        assert_ne!(witness_hash(&directory)?, old);
        fs::remove_dir_all(directory)?;
        Ok(())
    }
}
