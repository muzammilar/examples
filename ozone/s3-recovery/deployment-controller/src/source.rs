use crate::{Result, state};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
pub fn inputs(root: &Path) -> Result<Value> {
    let mut paths = vec![
        root.join("compose.yaml"),
        root.join("deploy/ozone.env"),
        root.join("config/backend-contract.json"),
    ];
    fn visit(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        state::real_tree(path, false)?;
        for e in fs::read_dir(path)? {
            let p = e?.path();
            let m = fs::symlink_metadata(&p)?;
            if m.file_type().is_symlink() {
                return Err("Source inventory contains a link".into());
            }
            if m.is_dir() {
                if p.file_name().is_some_and(|s| s == "target") {
                    continue;
                }
                visit(&p, out)?
            } else if m.is_file() {
                out.push(p);
            } else {
                return Err("Nonregular source".into());
            }
        }
        Ok(())
    }
    visit(&root.join("object-workload"), &mut paths)?;
    paths.sort();
    let mut map = serde_json::Map::new();
    for p in paths {
        map.insert(
            p.strip_prefix(root)?.to_str().ok_or("source path")?.into(),
            state::hash_file(&p)?.into(),
        );
    }
    Ok(map.into())
}
pub fn workload_manifest(root: &Path) -> Result<String> {
    let mut files = vec![
        "Cargo.toml".to_owned(),
        "Cargo.lock".into(),
        "Dockerfile".into(),
        ".dockerignore".into(),
    ];
    let mut src = fs::read_dir(root.join("object-workload/src"))?
        .map(|e| e.map(|v| v.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    src.sort();
    for p in src {
        state::regular(&p)?;
        if p.extension().is_some_and(|s| s == "rs") {
            files.push(format!(
                "src/{}",
                p.file_name().ok_or("source")?.to_str().ok_or("UTF8")?
            ));
        }
    }
    let mut text = String::new();
    for f in files {
        text.push_str(&format!(
            "{}  {f}\n",
            state::hash_file(&root.join("object-workload").join(&f))?
        ));
    }
    Ok(text)
}
pub fn controller_source(root: &Path) -> Result<Value> {
    let current = controller_inputs(root)?;
    let compiled: Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/controller-source.json"
    )))?;
    if current != compiled {
        return Err("Controller source changed or added since compilation; rebuild before publishing provenance".into());
    }
    Ok(current)
}
fn controller_inputs(root: &Path) -> Result<Value> {
    let dir = root.join("deployment-controller");
    let mut paths = vec![
        dir.join("Cargo.toml"),
        dir.join("Cargo.lock"),
        dir.join("build.rs"),
        dir.join("scripts/build-guard.sh"),
        root.join("Makefile"),
    ];
    fn collect(path: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
        state::real_tree(path, false)?;
        for e in fs::read_dir(path)? {
            let p = e?.path();
            let m = fs::symlink_metadata(&p)?;
            if m.file_type().is_symlink() {
                return Err("Controller source link".into());
            }
            if m.is_dir() {
                collect(&p, paths)?
            } else if m.is_file() {
                paths.push(p)
            } else {
                return Err("Nonregular controller source".into());
            }
        }
        Ok(())
    }
    collect(&dir.join("src"), &mut paths)?;
    paths.sort();
    let mut out = serde_json::Map::new();
    for p in paths {
        out.insert(
            p.strip_prefix(root)?
                .to_str()
                .ok_or("source path")?
                .to_owned(),
            state::hash_file(&p)?.into(),
        );
    }
    Ok(out.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiled_manifest_rejects_added_uncompiled_source() -> Result<()> {
        let original = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or("root")?;
        let compiled: Value = serde_json::from_str(include_str!(concat!(
            env!("OUT_DIR"),
            "/controller-source.json"
        )))?;
        let fixture = state::test_directory("source-set")?;
        for (name, _) in compiled.as_object().ok_or("manifest")? {
            let p = fixture.join(name);
            fs::create_dir_all(p.parent().ok_or("parent")?)?;
            fs::copy(original.join(name), p)?;
        }
        controller_source(&fixture)?;
        fs::create_dir_all(fixture.join("deployment-controller/src/new-module"))?;
        fs::write(
            fixture.join("deployment-controller/src/new-module/mod.rs"),
            "uncompiled",
        )?;
        assert!(controller_source(&fixture).is_err());
        fs::remove_dir_all(fixture)?;
        Ok(())
    }
}
