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
    regular(path)?;
    Ok(serde_json::from_reader(File::open(path)?)?)
}

pub fn write_json_once<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if path.exists() {
        let previous: serde_json::Value = read_json(path)?;
        if previous != serde_json::to_value(value)? {
            return Err(format!("Existing receipt differs: {}", path.display()).into());
        }
        regular(path)?;
        File::open(path)?.sync_all()?;
        File::open(path.parent().ok_or("receipt parent")?)?.sync_all()?;
        return Ok(());
    }
    let mut body = serde_json::to_vec_pretty(value)?;
    body.push(b'\n');
    write_once(path, &body)
}

pub fn write_once(path: &Path, body: &[u8]) -> Result<()> {
    real_tree(path, true)?;
    if path.exists() {
        regular(path)?;
        if fs::read(path)? != body {
            return Err(format!("Existing state differs: {}", path.display()).into());
        }
        regular(path)?;
        File::open(path)?.sync_all()?;
        File::open(path.parent().ok_or("receipt parent")?)?.sync_all()?;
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
    real_tree(path, true)?;
    if fs::symlink_metadata(path).is_ok() {
        regular(path)?;
    }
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

/// Validate every ancestor before accessing example-owned state. Existing entries
/// must be real files/directories; a symlink at any level is never an owned path.
pub fn real_tree(path: &Path, allow_missing: bool) -> Result<()> {
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!("Symlink in owned path {}", current.display()).into());
            }
            Ok(m) if !m.is_dir() && current != path => {
                return Err("Non-directory owned ancestor".into());
            }
            Ok(_) => {}
            Err(e) if allow_missing && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
pub fn regular(path: &Path) -> Result<()> {
    real_tree(path, false)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(format!("Required regular evidence {}", path.display()).into());
    }
    Ok(())
}
pub fn now() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}
pub fn hash_file(path: &Path) -> Result<String> {
    regular(path)?;
    let mut d = Sha256::new();
    let mut f = File::open(path)?;
    let mut b = [0; 8192];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        d.update(&b[..n]);
    }
    Ok(format!("{:x}", d.finalize()))
}
pub fn remove(path: &Path) -> Result<()> {
    regular(path)?;
    fs::remove_file(path)?;
    File::open(path.parent().ok_or("parent")?)?.sync_all()?;
    Ok(())
}

/// Evidence inventory has no source-tree exclusions: hidden/generated-looking
/// names are evidence too and may not disappear from a cleanup authorization.
pub fn evidence_tree(root: &Path) -> Result<serde_json::Value> {
    fn visit(
        root: &Path,
        path: &Path,
        out: &mut serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        real_tree(path, false)?;
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err("Evidence root must be a real directory".into());
        }
        for entry in fs::read_dir(path)? {
            let path = entry?.path();
            let kind = fs::symlink_metadata(&path)?.file_type();
            let name = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("UTF8 evidence path")?
                .to_owned();
            if kind.is_dir() {
                out.insert(format!("{name}/"), serde_json::Value::Null);
                visit(root, &path, out)?;
            } else if kind.is_file() {
                out.insert(name, hash_file(&path)?.into());
            } else {
                return Err("Evidence tree contains a link or special file".into());
            }
        }
        Ok(())
    }
    let mut out = serde_json::Map::new();
    visit(root, root, &mut out)?;
    Ok(out.into())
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
}
