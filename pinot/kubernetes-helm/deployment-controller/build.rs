use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
fn main() {
    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest"));
    let root = dir.parent().expect("root");
    let mut paths = vec![
        dir.join("Cargo.toml"),
        dir.join("Cargo.lock"),
        dir.join("build.rs"),
        dir.join("scripts/build-guard.sh"),
        root.join("Makefile"),
    ];
    fn collect(path: &Path, paths: &mut Vec<PathBuf>) {
        for e in fs::read_dir(path).expect("source tree") {
            let p = e.expect("entry").path();
            let m = fs::symlink_metadata(&p).expect("source type");
            assert!(!m.file_type().is_symlink(), "Controller source link");
            if m.is_dir() {
                collect(&p, paths)
            } else {
                assert!(m.is_file(), "Nonregular controller source");
                paths.push(p)
            }
        }
    }
    collect(&dir.join("src"), &mut paths);
    paths.sort();
    let mut map = serde_json::Map::new();
    for p in paths {
        println!("cargo:rerun-if-changed={}", p.display());
        let name = p
            .strip_prefix(root)
            .expect("local source")
            .to_str()
            .expect("UTF8");
        map.insert(
            name.into(),
            format!("{:x}", Sha256::digest(fs::read(&p).expect("source bytes"))).into(),
        );
    }
    println!("cargo:rerun-if-changed={}", dir.join("src").display());
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").expect("out")).join("controller-source.json"),
        serde_json::to_vec(&map).expect("json"),
    )
    .expect("manifest");
}
