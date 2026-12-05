use sha2::{Digest, Sha256};
use std::fs;
fn main() {
    let mut hash = Sha256::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/acknowledgements.rs",
        "src/disruption.rs",
        "src/operator.rs",
        "src/region.rs",
        "src/tests.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(fs::read(name).expect("phase reporter source"));
        hash.update([0]);
    }
    println!("cargo:rustc-env=PHASE_SOURCE_SHA256={:x}", hash.finalize());
}
