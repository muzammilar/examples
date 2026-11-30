use std::{
    env, fs,
    io::{self, ErrorKind},
    path::Path,
};

const WORKLOAD: &str = "telemetry-workload";

fn context_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "Generated context path must be a real directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn prepare(root: &Path, workload: &str) -> io::Result<()> {
    let root = root.canonicalize()?;
    let system = root
        .parent()
        .ok_or_else(|| io::Error::other("Missing system directory"))?;
    let source = system.join(workload);
    let link = root.join(workload);
    if !fs::symlink_metadata(&source)?.is_dir()
        || !fs::symlink_metadata(&link)?.is_symlink()
        || link.canonicalize()? != source
    {
        return Err(io::Error::other(
            "Workload link must point to the system's tracked source directory",
        ));
    }

    let build = root.join(".build");
    match fs::create_dir(&build) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !fs::symlink_metadata(&build)?.is_dir() {
        return Err(io::Error::other("Build parent must be a real directory"));
    }

    let target = build.join(workload);
    let previous = build.join(format!("{workload}.previous"));
    let mut present = context_exists(&target)?;
    if context_exists(&previous)? {
        if present {
            // The previous publish reached the target but left its backup.
            fs::remove_dir_all(&previous)?;
        } else {
            fs::rename(&previous, &target)?;
            present = true;
        }
    }
    let staging = tempfile::Builder::new()
        .prefix("workload-context-")
        .tempdir_in(build)?;
    let prepared = staging.path().join(workload);
    copy_source(&source, &prepared)?;

    if present {
        fs::rename(&target, &previous)?;
    }
    if let Err(error) = fs::rename(prepared, &target) {
        if present && let Err(restore) = fs::rename(&previous, &target) {
            return Err(io::Error::other(format!(
                "Publish failed ({error}); restore failed ({restore}). Previous context: {}",
                previous.display()
            )));
        }
        return Err(error);
    }
    if present {
        fs::remove_dir_all(previous)?;
    }
    Ok(())
}

fn copy_source(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if [".build", "results", "__pycache__"]
            .iter()
            .any(|ignored| name == *ignored)
        {
            continue;
        }
        let target = destination.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_source(&entry.path(), &target)?;
        } else if kind.is_file() {
            match fs::hard_link(entry.path(), &target) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::CrossesDevices
                            | ErrorKind::PermissionDenied
                            | ErrorKind::Unsupported
                    ) =>
                {
                    fs::copy(entry.path(), target)?;
                }
                Err(error) => return Err(error),
            }
        } else {
            return Err(io::Error::other(format!(
                "Non-regular workload source: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let workload = match args.as_slice() {
        [] => WORKLOAD,
        [name] if name == "orders-workload" => name,
        _ => return Err(io::Error::other("Run make prepare-rust from the example")),
    };
    prepare(&env::current_dir()?, workload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{MetadataExt, symlink},
        path::PathBuf,
    };

    fn fixture(base: &Path) -> io::Result<(PathBuf, PathBuf)> {
        let root = base.join("single-node");
        let source = base.join(WORKLOAD);
        fs::create_dir(&root)?;
        fs::create_dir(&source)?;
        fs::create_dir(source.join("schema"))?;
        fs::write(source.join("Dockerfile"), b"FROM scratch\n")?;
        fs::write(source.join("schema/input"), b"tracked")?;
        symlink("../telemetry-workload", root.join(WORKLOAD))?;
        Ok((root, source))
    }

    #[test]
    fn preserves_hard_links_skips_generated_paths_and_rebuilds_context() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (root, source) = fixture(temp.path())?;
        for name in [".build", "results", "__pycache__"] {
            fs::create_dir(source.join(name))?;
            fs::write(source.join(name).join("cache"), b"exclude")?;
        }
        prepare(&root, WORKLOAD)?;
        let context = root.join(".build").join(WORKLOAD);
        let file = context.join("schema/input");
        assert_eq!(fs::read(&file)?, b"tracked");
        assert_eq!(
            fs::metadata(&file)?.ino(),
            fs::metadata(source.join("schema/input"))?.ino()
        );
        for name in [".build", "results", "__pycache__"] {
            assert!(!context.join(name).exists());
        }
        fs::write(context.join("stale"), b"generated")?;
        prepare(&root, WORKLOAD)?;
        assert_eq!(fs::read(file)?, b"tracked");
        assert!(!context.join("stale").exists());
        Ok(())
    }

    #[test]
    fn refuses_linked_build_parent_and_target_without_touching_foreign_files() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (root, source) = fixture(temp.path())?;
        let foreign = temp.path().join("foreign");
        let build = root.join(".build");
        fs::create_dir(&foreign)?;
        fs::write(foreign.join("sentinel"), b"preserve")?;
        symlink(&foreign, &build)?;
        assert!(prepare(&root, WORKLOAD).is_err());
        assert_eq!(fs::read(foreign.join("sentinel"))?, b"preserve");
        assert!(!foreign.join(WORKLOAD).exists());

        fs::remove_file(&build)?;
        fs::create_dir(&build)?;
        symlink(source, build.join(WORKLOAD))?;
        assert!(prepare(&root, WORKLOAD).is_err());
        assert_eq!(
            fs::read(root.join(WORKLOAD).join("schema/input"))?,
            b"tracked"
        );
        Ok(())
    }

    #[test]
    fn rejected_new_source_leaves_previous_context_available() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (root, source) = fixture(temp.path())?;
        prepare(&root, WORKLOAD)?;
        let file = root.join(".build").join(WORKLOAD).join("schema/input");
        symlink("input", source.join("schema/link"))?;
        assert!(prepare(&root, WORKLOAD).is_err());
        assert_eq!(fs::read(file)?, b"tracked");
        Ok(())
    }

    #[test]
    fn retries_restore_the_old_context_at_the_publication_cutpoint() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (root, source) = fixture(temp.path())?;
        prepare(&root, WORKLOAD)?;
        let build = root.join(".build");
        let target = build.join(WORKLOAD);
        let previous = build.join(format!("{WORKLOAD}.previous"));
        fs::write(target.join("stale"), b"old context")?;
        fs::rename(&target, &previous)?;

        let broken = source.join("broken");
        symlink("missing", &broken)?;
        assert!(prepare(&root, WORKLOAD).is_err());
        assert_eq!(fs::read(target.join("stale"))?, b"old context");
        assert!(!previous.exists());

        fs::remove_file(broken)?;
        prepare(&root, WORKLOAD)?;
        assert_eq!(fs::read(target.join("schema/input"))?, b"tracked");
        assert!(!target.join("stale").exists());
        assert!(!previous.exists());
        Ok(())
    }

    #[test]
    fn rejects_an_unrelated_source_link_inside_the_same_tree() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (root, _) = fixture(temp.path())?;
        fs::create_dir(temp.path().join("other"))?;
        fs::remove_file(root.join(WORKLOAD))?;
        symlink("../other", root.join(WORKLOAD))?;
        assert!(prepare(&root, WORKLOAD).is_err());
        assert!(!root.join(".build").exists());
        Ok(())
    }
}
