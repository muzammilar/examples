use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let mut hashes = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/audit.rs",
        "src/identity.rs",
        "src/traffic.rs",
        "src/runtime.rs",
    ] {
        let path = fs::canonicalize(root.join(name)).expect("report source path");
        println!("cargo:rerun-if-changed={}", path.display());
        let content = fs::read(path).expect("report source input");
        hashes.push_str(&format!("{:x}", Sha256::digest(content)));
    }
    println!(
        "cargo:rustc-env=REPORT_SOURCE_SHA256={:x}",
        Sha256::digest(hashes)
    );
}
