use crate::Result;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn materialize(root: &Path) -> Result<String> {
    let root = root.canonicalize()?;
    let link = root.join("object-workload");
    if !fs::symlink_metadata(&link)?.file_type().is_symlink() {
        return Err("object-workload must remain the tracked source symlink".into());
    }
    let source = link.canonicalize()?;
    let expected = root
        .parent()
        .ok_or("Missing system directory")?
        .join("s3-recovery/object-workload")
        .canonicalize()?;
    if source != expected {
        return Err("Workload symlink points outside its repository source".into());
    }
    let build = root.join(".build");
    match fs::symlink_metadata(&build) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err("Generated build parent must be a real directory, not a symlink".into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&build)?,
        Err(error) => return Err(error.into()),
    }
    let target = build.join("object-workload");
    if target.starts_with(&source) || source.starts_with(&target) {
        return Err("Generated Docker context overlaps the tracked workload source".into());
    }
    match fs::symlink_metadata(&target) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err("Generated Docker context must be a real directory, not a symlink".into());
        }
        Ok(_) => fs::remove_dir_all(&target)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    copy_source(&source, &target)?;
    let manifest = image_manifest(&target)?;
    crate::state::replace_file(&root.join(".build/source.sha256"), manifest.as_bytes())?;
    Ok(manifest)
}

fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn copy_source(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for path in entries(source)? {
        let name = path.file_name().ok_or("Missing source filename")?;
        if ["target", ".git", ".build"]
            .iter()
            .any(|excluded| name == *excluded)
        {
            continue;
        }
        let destination = target.join(name);
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_dir() {
            copy_source(&path, &destination)?;
        } else if kind.is_file() {
            if fs::hard_link(&path, &destination).is_err() {
                fs::copy(&path, &destination)?;
            }
        } else {
            return Err(format!("Unsupported source entry: {}", path.display()).into());
        }
    }
    Ok(())
}

pub fn image_manifest(context: &Path) -> Result<String> {
    let mut names = ["Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"]
        .map(PathBuf::from)
        .to_vec();
    // Match the unchanged workload Dockerfile's embedded inventory exactly.
    // New nested/non-Rust include files must not silently escape cache validation.
    for path in entries(&context.join("src"))? {
        if !path.is_file() || path.extension().is_none_or(|extension| extension != "rs") {
            return Err(
                "Workload inventory changed; update its embedded manifest before cached reuse"
                    .into(),
            );
        }
        names.push(path.strip_prefix(context)?.to_path_buf());
    }
    let mut manifest = String::new();
    for name in names {
        let digest = Sha256::digest(fs::read(context.join(&name))?);
        manifest.push_str(&format!("{digest:x}  {}\n", name.display()));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runtime_build_input_changes_the_embedded_manifest() -> Result<()> {
        let temporary = crate::state::test_directory("manifest")?;
        fs::create_dir(temporary.join("src"))?;
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "Dockerfile",
            ".dockerignore",
            "src/main.rs",
            "src/storage.rs",
        ] {
            fs::write(temporary.join(name), "original")?;
        }
        let original = image_manifest(&temporary)?;
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "Dockerfile",
            ".dockerignore",
            "src/main.rs",
            "src/storage.rs",
        ] {
            fs::write(temporary.join(name), "changed")?;
            assert_ne!(
                image_manifest(&temporary)?,
                original,
                "unhashed build input {name}"
            );
            fs::write(temporary.join(name), "original")?;
        }
        fs::write(temporary.join("src/included-data.json"), "unhashed")?;
        assert!(image_manifest(&temporary).is_err());
        fs::remove_dir_all(temporary)?;
        Ok(())
    }

    #[test]
    fn materialization_excludes_build_products_and_rejects_external_symlinks() -> Result<()> {
        let temporary = crate::state::test_directory("source")?;
        let root = temporary.join("ozone/single-node");
        let source = temporary.join("ozone/s3-recovery/object-workload");
        fs::create_dir_all(source.join("src"))?;
        fs::create_dir_all(source.join("target"))?;
        fs::create_dir_all(&root)?;
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "Dockerfile",
            ".dockerignore",
            "src/main.rs",
        ] {
            fs::write(source.join(name), name)?;
        }
        fs::write(source.join("target/large-artifact"), "exclude")?;
        std::os::unix::fs::symlink(
            "../s3-recovery/object-workload",
            root.join("object-workload"),
        )?;
        let expected = image_manifest(&source)?;
        assert_eq!(materialize(&root)?, expected);
        assert!(!root.join(".build/object-workload/target").exists());
        // Replacing the generated manifest must unlink an existing leaf link,
        // never truncate the tracked source it points at.
        let manifest = root.join(".build/source.sha256");
        fs::remove_file(&manifest)?;
        std::os::unix::fs::symlink(source.join("Cargo.toml"), &manifest)?;
        assert_eq!(materialize(&root)?, expected);
        assert_eq!(fs::read(source.join("Cargo.toml"))?, b"Cargo.toml");
        assert!(fs::symlink_metadata(&manifest)?.file_type().is_file());
        fs::remove_file(root.join("object-workload"))?;
        std::os::unix::fs::symlink(&temporary, root.join("object-workload"))?;
        assert!(materialize(&root).is_err());
        fs::remove_dir_all(temporary)?;
        Ok(())
    }

    #[test]
    fn symlinked_build_parent_cannot_delete_the_tracked_source() -> Result<()> {
        let temporary = crate::state::test_directory("build-parent-sentinel")?;
        let root = temporary.join("ozone/single-node");
        let source = temporary.join("ozone/s3-recovery/object-workload");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(source.join("src"))?;
        fs::write(source.join("Cargo.toml"), "tracked source sentinel")?;
        std::os::unix::fs::symlink(
            "../s3-recovery/object-workload",
            root.join("object-workload"),
        )?;
        std::os::unix::fs::symlink("../s3-recovery", root.join(".build"))?;
        assert!(materialize(&root).is_err());
        let sentinel = fs::read(source.join("Cargo.toml")).ok();
        fs::remove_dir_all(temporary)?;
        assert_eq!(
            sentinel,
            Some(b"tracked source sentinel".to_vec()),
            "materialization deleted the fake tracked source through its build-parent symlink"
        );
        Ok(())
    }

    #[test]
    fn generated_context_overlapping_source_is_rejected_before_deletion() -> Result<()> {
        for shape in ["equal", "parent", "child"] {
            let temporary = crate::state::test_directory("source-overlap-sentinel")?;
            let root = temporary.join("ozone/single-node");
            let source_link = temporary.join("ozone/s3-recovery/object-workload");
            let target = root.join(".build/object-workload");
            fs::create_dir_all(&target)?;
            fs::create_dir_all(source_link.parent().ok_or("Fixture source parent")?)?;
            fs::write(target.join("Cargo.toml"), "overlap sentinel")?;
            let source = match shape {
                "parent" => root.join(".build"),
                "child" => target.join("nested-source"),
                _ => target.clone(),
            };
            fs::create_dir_all(&source)?;
            std::os::unix::fs::symlink(&source, &source_link)?;
            std::os::unix::fs::symlink(
                "../s3-recovery/object-workload",
                root.join("object-workload"),
            )?;
            assert!(materialize(&root).is_err());
            let sentinel = fs::read(target.join("Cargo.toml")).ok();
            fs::remove_dir_all(temporary)?;
            assert_eq!(
                sentinel,
                Some(b"overlap sentinel".to_vec()),
                "overlapping source was deleted before rejection"
            );
        }
        Ok(())
    }
}
