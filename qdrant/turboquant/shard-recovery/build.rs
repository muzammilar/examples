use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut hash = Sha256::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/policy.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        hash.update(
            format!(
                "{:x}",
                Sha256::digest(fs::read(root.join(name)).expect("read source"))
            )
            .as_bytes(),
        );
    }
    println!(
        "cargo:rustc-env=QDRANT_RECOVERY_SOURCE={:x}",
        hash.finalize()
    );
}
