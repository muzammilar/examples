use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut material = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/process.rs",
        "src/workflow.rs",
        "src/prelaunch.rs",
        "src/prelaunch-case.json",
    ] {
        println!("cargo:rerun-if-changed={name}");
        material += &format!(
            "{name}:{:x}\n",
            Sha256::digest(fs::read(root.join(name)).unwrap())
        );
    }
    println!(
        "cargo:rustc-env=HOST_ARCHIVE_SOURCE_SHA256={:x}",
        Sha256::digest(material)
    );
}
