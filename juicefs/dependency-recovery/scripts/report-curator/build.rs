use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let mut hashes = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/audit.rs",
        "src/logical_copy.rs",
        "src/main.rs",
        "src/readiness.rs",
        "src/resources.rs",
        "src/teardown.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        hashes.push_str(&format!(
            "{:x}",
            Sha256::digest(fs::read(root.join(name)).expect("read report source"))
        ));
    }
    println!(
        "cargo:rustc-env=JUICEFS_REPORT_SOURCE_SHA256={:x}",
        Sha256::digest(hashes)
    );
}
