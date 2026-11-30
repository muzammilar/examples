use sha2::{Digest, Sha256};
use std::{fs, io};

fn main() -> io::Result<()> {
    let mut combined = Sha256::new();
    for input in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/baseline.rs",
        "src/cells.rs",
        "src/recovery.rs",
        "src/resources.rs",
        "src/storage.rs",
        "src/witness.rs",
        "../resource-reducer/Cargo.toml",
        "../resource-reducer/src/lib.rs",
    ] {
        println!("cargo:rerun-if-changed={input}");
        combined.update(format!("{:x}", Sha256::digest(fs::read(input)?)));
    }
    println!(
        "cargo:rustc-env=COMPARISON_REPORT_SOURCE_SHA256={:x}",
        combined.finalize()
    );
    Ok(())
}
