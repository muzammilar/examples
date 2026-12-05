use sha2::{Digest, Sha256};
use std::{fs, path::Path};
fn main() {
    let mut hash = Sha256::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/policy.rs",
        "src/config.rs",
        "src/lab.rs",
        "src/process.rs",
        "src/state.rs",
        "src/operations.rs",
    ] {
        println!("cargo:rerun-if-changed={name}");
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(fs::read(Path::new(name)).expect("controller source"));
        hash.update([0]);
    }
    println!(
        "cargo:rustc-env=CONTROLLER_SOURCE_SHA256={:x}",
        hash.finalize()
    );
    let phase = Path::new("../scripts/observation-report");
    let mut h = Sha256::new();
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
        let path = phase.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        h.update(name.as_bytes());
        h.update([0]);
        h.update(fs::read(path).expect("phase reporter source"));
        h.update([0]);
    }
    println!("cargo:rustc-env=PHASE_SOURCE_SHA256={:x}", h.finalize());
    let binary = Path::new("../.build/observation-report/debug/greptime-observation-report");
    println!("cargo:rerun-if-changed={}", binary.display());
    println!(
        "cargo:rustc-env=PHASE_BINARY_SHA256={:x}",
        Sha256::digest(
            fs::read(binary)
                .expect("Run make build-observation-report before building the controller")
        )
    );
}
