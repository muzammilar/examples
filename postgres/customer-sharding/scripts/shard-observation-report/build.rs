use sha2::{Digest, Sha256};
use std::fs;

fn main() -> std::io::Result<()> {
    let mut source = Sha256::new();
    for name in ["Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs"] {
        println!("cargo:rerun-if-changed={name}");
        source.update(format!("{:x}", Sha256::digest(fs::read(name)?)));
    }
    println!(
        "cargo:rustc-env=OBSERVATION_SOURCE_SHA256={:x}",
        source.finalize()
    );
    Ok(())
}
