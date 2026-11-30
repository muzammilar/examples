use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};
fn walk(root: &Path, folder: &Path, files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(
            !metadata.file_type().is_symlink(),
            "Controller input may not be a symlink"
        );
        if metadata.is_dir() {
            walk(root, &path, files)
        } else {
            files.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                format!("{:x}", Sha256::digest(fs::read(&path).unwrap())),
            );
        }
    }
}
fn main() {
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    for name in ["Cargo.toml", "Cargo.lock", "build.rs", "src", "tests"] {
        println!("cargo:rerun-if-changed={}", root.join(name).display());
    }
    let mut files = BTreeMap::new();
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        files.insert(
            name.to_owned(),
            format!("{:x}", Sha256::digest(fs::read(root.join(name)).unwrap())),
        );
    }
    for name in ["src", "tests"] {
        walk(&root, &root.join(name), &mut files);
    }
    // lib.rs includes this tracked workload source directly.
    let name = "../kv-workload/src/limits.rs";
    let limits = root.join(name);
    assert!(
        fs::symlink_metadata(&limits).unwrap().is_file(),
        "Workload limits must be a regular source file"
    );
    println!("cargo:rerun-if-changed={}", limits.display());
    let limits = limits.canonicalize().unwrap();
    println!("cargo:rerun-if-changed={}", limits.display());
    files.insert(
        name.to_owned(),
        format!("{:x}", Sha256::digest(fs::read(limits).unwrap())),
    );
    fs::write(
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
            .join("controller-source.json"),
        serde_json::to_string(&files).unwrap(),
    )
    .unwrap();
}
