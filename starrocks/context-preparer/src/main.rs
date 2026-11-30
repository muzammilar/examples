//! Materialize the two declared StarRocks build inputs into this example only.
use std::{
    env, fs,
    io::{self, ErrorKind},
    path::Path,
};

fn real_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "Expected real generated directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn prepare(root: &Path, names: &[String]) -> io::Result<()> {
    let root = std::path::absolute(root)?;
    if root.canonicalize()? != root {
        return Err(io::Error::other(
            "Example ancestry must be unlinked and canonical",
        ));
    }
    let profile = root
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    let allowed: &[&str] = match profile {
        "single-node" | "docker-compose-cluster" => &["mutable-orders", "docker"],
        "kubernetes-operator" => &["mutable-orders"],
        _ => return Err(io::Error::other("Run from a StarRocks example")),
    };
    if names.is_empty()
        || names
            .iter()
            .enumerate()
            .any(|(i, n)| !allowed.contains(&n.as_str()) || names[..i].contains(n))
    {
        return Err(io::Error::other(
            "Expected distinct declared build input names",
        ));
    }
    let system = root
        .parent()
        .ok_or_else(|| io::Error::other("Missing source parent"))?;
    for name in names {
        let source = system.join(name);
        let link = root.join(name);
        if !fs::symlink_metadata(&source)?.is_dir()
            || fs::read_link(&link)? != Path::new("..").join(name)
            || link.canonicalize()? != source
        {
            return Err(io::Error::other(
                "Build input must use its declared StarRocks source link",
            ));
        }
    }
    let build = root.join(".build");
    if !real_directory(&build)? {
        fs::create_dir(&build)?;
    }
    let lock_path = build.join("context-preparation.lock");
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other("Expected regular preparation lock"));
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()?;
    // Restore interrupted publication before preparing another generation.
    for name in names {
        let target = build.join(name);
        let previous = build.join(format!("{name}.previous"));
        let present = real_directory(&target)?;
        if real_directory(&previous)? {
            if present {
                fs::remove_dir_all(&previous)?;
            } else {
                fs::rename(&previous, &target)?;
            }
        }
    }
    let staging = tempfile::Builder::new()
        .prefix("context-")
        .tempdir_in(&build)?;
    for name in names {
        copy_source(&system.join(name), &staging.path().join(name))?;
    }
    for name in names {
        let target = build.join(name);
        let previous = build.join(format!("{name}.previous"));
        let present = real_directory(&target)?;
        if present {
            fs::rename(&target, &previous)?;
        }
        if let Err(error) = fs::rename(staging.path().join(name), &target) {
            if present && let Err(restore) = fs::rename(&previous, &target) {
                return Err(io::Error::other(format!(
                    "Publish failed ({error}); restoring {} failed ({restore})",
                    previous.display()
                )));
            }
            return Err(error);
        }
        if present {
            fs::remove_dir_all(previous)?;
        }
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
    prepare(
        &env::current_dir()?,
        &env::args().skip(1).collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{MetadataExt, symlink},
        path::PathBuf,
    };

    fn fixture() -> io::Result<(tempfile::TempDir, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("single-node");
        fs::create_dir(&root)?;
        for name in ["mutable-orders", "docker"] {
            fs::create_dir(temp.path().join(name))?;
            fs::write(temp.path().join(name).join("input"), b"tracked bytes")?;
            symlink(format!("../{name}"), root.join(name))?;
        }
        Ok((temp, root.canonicalize()?))
    }
    fn names() -> Vec<String> {
        vec!["mutable-orders".into(), "docker".into()]
    }

    #[test]
    fn materializes_both_inputs_as_hardlinks_and_replaces_stale_files() -> io::Result<()> {
        let (temp, root) = fixture()?;
        let cache = temp.path().join("mutable-orders/results");
        fs::create_dir(&cache)?;
        fs::write(cache.join("ignored"), b"cache")?;
        prepare(&root, &names())?;
        for name in names() {
            let source = temp.path().join(&name).join("input");
            let output = root.join(".build").join(&name).join("input");
            assert_eq!(fs::read(&output)?, fs::read(&source)?);
            assert_eq!(fs::metadata(output)?.ino(), fs::metadata(source)?.ino());
        }
        assert!(!root.join(".build/mutable-orders/results").exists());
        fs::write(root.join(".build/docker/stale"), b"old")?;
        prepare(&root, &names())?;
        assert!(!root.join(".build/docker/stale").exists());
        Ok(())
    }

    #[test]
    fn bad_second_source_preserves_both_prior_contexts() -> io::Result<()> {
        let (temp, root) = fixture()?;
        prepare(&root, &names())?;
        fs::write(root.join(".build/mutable-orders/old"), b"retain")?;
        symlink("missing", temp.path().join("docker/linked"))?;
        assert!(prepare(&root, &names()).is_err());
        assert_eq!(fs::read(root.join(".build/mutable-orders/old"))?, b"retain");
        assert_eq!(
            fs::read(root.join(".build/docker/input"))?,
            b"tracked bytes"
        );
        Ok(())
    }

    #[test]
    fn interrupted_publish_restores_previous_before_rejected_prepare() -> io::Result<()> {
        let (temp, root) = fixture()?;
        prepare(&root, &names())?;
        let build = root.join(".build");
        fs::rename(build.join("docker"), build.join("docker.previous"))?;
        symlink("input", temp.path().join("docker/link"))?;
        assert!(prepare(&root, &names()).is_err());
        assert_eq!(fs::read(build.join("docker/input"))?, b"tracked bytes");
        assert!(!build.join("docker.previous").exists());
        Ok(())
    }

    #[test]
    fn linked_build_target_and_foreign_source_are_refused() -> io::Result<()> {
        let (temp, root) = fixture()?;
        let foreign = temp.path().join("foreign");
        fs::create_dir(&foreign)?;
        fs::write(foreign.join("sentinel"), b"preserve")?;
        symlink(&foreign, root.join(".build"))?;
        assert!(prepare(&root, &names()).is_err());
        fs::remove_file(root.join(".build"))?;
        fs::create_dir(root.join(".build"))?;
        symlink(&foreign, root.join(".build/docker"))?;
        assert!(prepare(&root, &names()).is_err());
        fs::remove_file(root.join(".build/docker"))?;
        fs::remove_file(root.join("docker"))?;
        symlink("../foreign", root.join("docker"))?;
        assert!(prepare(&root, &names()).is_err());
        assert_eq!(fs::read(foreign.join("sentinel"))?, b"preserve");
        Ok(())
    }

    #[test]
    fn rejects_unknown_duplicate_and_operator_only_names_before_build() -> io::Result<()> {
        let (_temp, root) = fixture()?;
        for names in [
            vec![],
            vec!["../docker".into()],
            vec!["docker".into(), "docker".into()],
        ] {
            assert!(prepare(&root, &names).is_err());
            assert!(!root.join(".build").exists());
        }
        let operator = root.parent().unwrap().join("kubernetes-operator");
        fs::create_dir(&operator)?;
        assert!(prepare(&operator, &["docker".into()]).is_err());
        Ok(())
    }
}
