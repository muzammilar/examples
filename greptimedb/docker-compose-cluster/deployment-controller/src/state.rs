use crate::NativeResult;
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
pub fn unique_name() -> NativeResult<String> {
    Ok(format!(
        "{}-{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}
pub fn real_tree(path: &Path, absent: bool) -> NativeResult<()> {
    for p in path.ancestors() {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => (),
            Err(e) if absent && e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(format!("Unowned directory ancestry: {}", p.display()).into()),
        }
    }
    Ok(())
}

pub fn fence_guard(root: &Path) -> NativeResult<()> {
    match fs::symlink_metadata(root.join("results/controller-fence-unresolved.json")) {
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>Ok(()),
        _=>Err("Unresolved native process fence: preserve captures and diagnose before any stateful command".into()),
    }
}
pub fn retain_unresolved_fence(root: &Path, group: i32, reason: &str) -> NativeResult<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let results = root.join("results");
    real_tree(&results, false)?;
    let path = results.join("controller-fence-unresolved.json");
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    serde_json::to_writer_pretty(
        &mut file,
        &serde_json::json!({"format":1,"group":group,"error":reason,"authority":"No subsequent native commands, including recovery. Manual diagnosis required; preserve original process captures."}),
    )?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::File::open(results)?.sync_all()?;
    Ok(())
}
