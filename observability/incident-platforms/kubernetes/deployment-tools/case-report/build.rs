use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut hashes = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/resources.rs",
        "src/evidence.rs",
        "src/kind_identity.rs",
        "src/phases.rs",
        "src/bootstrap.rs",
        "src/bootstrap_command.rs",
        "src/signoz_bootstrap.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        hashes.push_str(&format!(
            "{:x}",
            Sha256::digest(fs::read(root.join(name)).unwrap())
        ));
    }
    println!(
        "cargo:rustc-env=REPORT_SOURCE_SHA256={:x}",
        Sha256::digest(hashes)
    );
}
