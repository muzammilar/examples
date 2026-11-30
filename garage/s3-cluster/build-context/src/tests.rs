use super::*;
use std::{
    os::unix::fs::symlink,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Result<Self> {
        let base = env::temp_dir().canonicalize()?.join(format!(
            "garage-context-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let root = base.join("repo/garage/s3-cluster");
        fs::create_dir_all(&root)?;
        let repository = base.join("repo");
        for directory in [
            "object-storage/client",
            "object-storage/multipart-workload",
            "garage/s3-cluster/tests",
            "garage/s3-cluster/multipart-workload",
        ] {
            fs::create_dir_all(repository.join(directory))?;
        }
        for &name in SHARED {
            fs::write(
                repository.join("object-storage/client").join(name),
                format!("shared {name}"),
            )?;
        }
        fs::write(
            repository.join("object-storage/client/untracked.py"),
            b"local-only Python",
        )?;
        for (_, path) in LOCAL {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, format!("local {path}", path = path.display()))?;
        }
        fs::write(
            repository.join("object-storage/multipart-workload/main.py"),
            b"multipart implementation",
        )?;
        fs::write(
            repository.join("object-storage/multipart-workload/test_protocol.py"),
            b"multipart control",
        )?;
        symlink("../../object-storage/client", root.join("s3-workload"))?;
        symlink(
            "../../../object-storage/multipart-workload/main.py",
            root.join("multipart-workload/main.py"),
        )?;
        symlink(
            "../../../object-storage/multipart-workload/test_protocol.py",
            root.join("tests/test_multipart.py"),
        )?;
        Ok(Self { base, root })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}
#[test]
fn regular_context_bytes_overrides_and_repeated_prepare() -> Result<()> {
    let fixture = Fixture::new()?;
    let context = prepare(&fixture.root)?;
    assert_eq!(
        fs::read(context.join("workload.py"))?,
        b"shared workload.py"
    );
    assert_eq!(
        fs::read(context.join("traffic.py"))?,
        fs::read(fixture.root.join("scripts/traffic.py"))?
    );
    assert_eq!(
        fs::read(context.join("multipart_workload.py"))?,
        b"multipart implementation"
    );
    assert_eq!(
        fs::read(context.join("test_multipart.py"))?,
        b"multipart control"
    );
    assert!(!context.join("untracked.py").exists());
    assert!(fs::read_dir(&context)?.all(|p| p.unwrap().file_type().unwrap().is_file()));
    fs::write(context.join("generated-stale"), b"stale")?;
    prepare(&fixture.root)?;
    assert!(!context.join("generated-stale").exists());
    assert_eq!(
        fs::read(fixture.base.join("repo/object-storage/client/workload.py"))?,
        b"shared workload.py"
    );
    Ok(())
}
#[test]
fn build_or_target_links_preserve_external_bytes() -> Result<()> {
    for parent in [true, false] {
        let fixture = Fixture::new()?;
        let outside = fixture.base.join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("keep"), b"foreign")?;
        let target = if parent {
            fixture.root.join(".build")
        } else {
            fs::create_dir(fixture.root.join(".build"))?;
            fixture.root.join(".build/tools")
        };
        symlink(&outside, target)?;
        assert!(prepare(&fixture.root).is_err());
        assert_eq!(fs::read(outside.join("keep"))?, b"foreign");
    }
    Ok(())
}
#[test]
fn invalid_or_linked_input_does_not_remove_current_context() -> Result<()> {
    let fixture = Fixture::new()?;
    let context = prepare(&fixture.root)?;
    fs::write(context.join("keep"), b"existing generated evidence")?;
    fs::remove_file(fixture.root.join("scripts/storage_usage.py"))?;
    symlink(
        fixture.root.join("scripts/traffic.py"),
        fixture.root.join("scripts/storage_usage.py"),
    )?;
    assert!(prepare(&fixture.root).is_err());
    assert_eq!(
        fs::read(context.join("keep"))?,
        b"existing generated evidence"
    );
    Ok(())
}
#[test]
fn changed_declared_alias_and_nested_generated_link_are_refused() -> Result<()> {
    let fixture = Fixture::new()?;
    let context = prepare(&fixture.root)?;
    let alias = fixture.root.join("s3-workload");
    fs::remove_file(&alias)?;
    symlink(fixture.base.join("repo/object-storage/client"), &alias)?;
    assert!(prepare(&fixture.root).is_err());
    fs::remove_file(&alias)?;
    symlink("../../object-storage/client", &alias)?;
    symlink(
        fixture.root.join("scripts/storage_usage.py"),
        context.join("nested-link"),
    )?;
    assert!(prepare(&fixture.root).is_err());
    assert!(
        context
            .join("nested-link")
            .symlink_metadata()?
            .file_type()
            .is_symlink()
    );
    Ok(())
}
