use sha2::{Digest, Sha256};
use std::fs;

fn main() {
    let mut material = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/evidence.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        material.push_str(&format!("{:x}", Sha256::digest(fs::read(name).unwrap())));
    }
    println!(
        "cargo:rustc-env=OBSERVER_SOURCE_SHA256={:x}",
        Sha256::digest(material.as_bytes())
    );
}
