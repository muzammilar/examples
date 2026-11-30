use sha2::{Digest, Sha256};
use std::fs;

fn main() {
    let mut sources = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/history.rs",
        "src/traffic.rs",
        "src/report.rs",
        "src/topology.rs",
    ] {
        let bytes = fs::read(name).expect("evidence source file");
        sources.push_str(&format!("{:x}", Sha256::digest(bytes)));
        println!("cargo:rerun-if-changed={name}");
    }
    println!(
        "cargo:rustc-env=EVIDENCE_SOURCE_SHA256={:x}",
        Sha256::digest(sources)
    );
}
