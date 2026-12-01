use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut digest = Sha256::new();
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/fault.rs",
    ] {
        println!("cargo:rerun-if-changed={file}");
        let bytes = fs::read(root.join(file)).expect("read native evidence source");
        digest.update(format!("{:x}", Sha256::digest(bytes)).as_bytes());
    }
    println!(
        "cargo:rustc-env=NEON_STORAGE_SOURCE_SHA256={:x}",
        digest.finalize()
    );
}
