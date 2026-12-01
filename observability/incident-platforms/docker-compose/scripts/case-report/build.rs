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
        "src/history.rs",
        "src/live.rs",
        "src/custody.rs",
        "../resource-reducer/Cargo.toml",
        "../resource-reducer/src/lib.rs",
    ] {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        hashes.push_str(&format!("{:x}", Sha256::digest(fs::read(path).unwrap())));
    }
    println!(
        "cargo:rustc-env=CUSTODY_SOURCE_SHA256={:x}",
        Sha256::digest(hashes)
    );
}
