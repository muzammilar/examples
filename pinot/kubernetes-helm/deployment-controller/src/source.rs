//! Self-contained workload materialization and complete source provenance.
use crate::{Result, state};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
fn files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    state::real_tree(dir, false)?;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_symlink() {
            return Err("Nested source links are not allowed".into());
        }
        if kind.is_dir() {
            if path
                .file_name()
                .is_some_and(|s| s == "target" || s == ".build" || s == ".git")
            {
                continue;
            }
            files(root, &path, out)?;
        } else if kind.is_file() {
            if !path.starts_with(root) {
                return Err("Source escaped its owned root".into());
            }
            out.push(path);
        } else {
            return Err("Nonregular source entry".into());
        }
    }
    Ok(())
}
pub fn workload(root: &Path) -> Result<PathBuf> {
    let alias = root.join("delivery-workload");
    if fs::read_link(&alias)? != Path::new("../delivery-status/delivery-workload") {
        return Err("Workload alias must target the tracked delivery-status source".into());
    }
    let expected = root
        .parent()
        .ok_or("system root")?
        .join("delivery-status/delivery-workload");
    state::real_tree(&expected, false)?;
    if alias.canonicalize()? != expected.canonicalize()? {
        return Err("Workload alias resolves outside its declared source".into());
    }
    Ok(expected)
}
pub fn materialize(root: &Path) -> Result<Value> {
    let src = workload(root)?;
    let target = root.join(".build/delivery-workload");
    state::real_tree(&target, true)?;
    let build = root.join(".build");
    state::real_tree(&build, true)?;
    fs::create_dir_all(&build)?;
    let build = build.canonicalize()?;
    if !target.starts_with(&build)
        || target == src
        || src.starts_with(&target)
        || target.starts_with(&src)
    {
        return Err("Generated build context overlaps tracked source".into());
    }
    if target.exists() {
        tree(&target)?;
        fs::remove_dir_all(&target)?;
    }
    fs::create_dir(&target)?;
    let mut paths = Vec::new();
    files(&src, &src, &mut paths)?;
    paths.sort();
    let mut manifest = serde_json::Map::new();
    for p in paths {
        let relative = p.strip_prefix(&src)?;
        let destination = target.join(relative);
        fs::create_dir_all(destination.parent().ok_or("context parent")?)?;
        if fs::hard_link(&p, &destination).is_err() {
            fs::copy(&p, &destination)?;
        }
        manifest.insert(
            relative.to_str().ok_or("UTF8 source")?.into(),
            state::hash_file(&p)?.into(),
        );
    }
    Ok(manifest.into())
}
pub fn tree(dir: &Path) -> Result<Value> {
    let mut paths = Vec::new();
    files(dir, dir, &mut paths)?;
    paths.sort();
    let mut map = serde_json::Map::new();
    for p in paths {
        map.insert(
            p.strip_prefix(dir)?.to_str().ok_or("source path")?.into(),
            state::hash_file(&p)?.into(),
        );
    }
    Ok(map.into())
}
pub fn inputs(root: &Path) -> Result<Value> {
    let mut map = serde_json::Map::new();
    for path in [
        "deploy/schema.json",
        "deploy/table.json",
        "deploy/values.json",
        "config/backend-contract.json",
        "config/images.json",
    ] {
        map.insert(path.into(), state::hash_file(&root.join(path))?.into());
    }
    map.insert("workload".into(), tree(&workload(root)?)?);
    Ok(map.into())
}
pub fn controller_source(root: &Path) -> Result<Value> {
    let crate_dir = root.join("deployment-controller");
    let mut paths = vec![
        root.join("Makefile"),
        crate_dir.join("Cargo.toml"),
        crate_dir.join("Cargo.lock"),
        crate_dir.join("build.rs"),
        crate_dir.join("scripts/build-guard.sh"),
    ];
    files(&crate_dir.join("src"), &crate_dir.join("src"), &mut paths)?;
    paths.sort();
    let mut map = serde_json::Map::new();
    for path in paths {
        map.insert(
            path.strip_prefix(root)?.to_str().ok_or("source")?.into(),
            state::hash_file(&path)?.into(),
        );
    }
    let current = Value::Object(map);
    let compiled: Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/controller-source.json"
    )))?;
    if current != compiled {
        return Err(
            "Controller source changed/added after compilation; rebuild before work or publication"
                .into(),
        );
    }
    Ok(current)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn symlinked_build_parent_cannot_delete_source() -> Result<()> {
        let root = state::test_directory("materialize")?;
        let system = root.join("pinot");
        let example = system.join("kubernetes-helm");
        let source = system.join("delivery-status/delivery-workload");
        fs::create_dir_all(&example)?;
        fs::create_dir_all(&source)?;
        fs::write(source.join("sentinel"), b"tracked")?;
        std::os::unix::fs::symlink(
            "../delivery-status/delivery-workload",
            example.join("delivery-workload"),
        )?;
        std::os::unix::fs::symlink("../delivery-status", example.join(".build"))?;
        assert!(materialize(&example).is_err());
        assert_eq!(fs::read(source.join("sentinel"))?, b"tracked");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
