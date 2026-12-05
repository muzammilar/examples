use sha2::{Digest, Sha256};
use std::{env, fs, io::Write, path::Path};

fn regular(path: &Path) {
    for parent in path.ancestors().skip(1) {
        assert!(fs::symlink_metadata(parent).unwrap().is_dir());
        assert!(
            !fs::symlink_metadata(parent)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
    let metadata = fs::symlink_metadata(path).unwrap();
    assert!(metadata.is_file() && !metadata.file_type().is_symlink());
}

fn materialize(path: &Path, bytes: &[u8]) {
    assert!(!path.is_symlink(), "Refuse a linked materialized output");
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    fs::rename(temporary, path).unwrap();
}

fn materialize_source(path: &Path, source: &Path, bytes: &[u8]) -> &'static str {
    assert!(!path.is_symlink(), "Refuse a linked materialized source");
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let mode = match fs::hard_link(source, &temporary) {
        Ok(()) => "hardlink",
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::CrossesDevices
            ) =>
        {
            // EXDEV, Darwin ENOTSUP, Linux EOPNOTSUPP: copy only when this
            // filesystem cannot create the requested source hard link.
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .unwrap();
            file.write_all(bytes).unwrap();
            file.sync_all().unwrap();
            "copy"
        }
        Err(error) => panic!("Materialize shared source: {error}"),
    };
    // Replace the directory entry; never write through an existing hard link.
    fs::rename(temporary, path).unwrap();
    mode
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = env::var_os("OUT_DIR").unwrap();
    let output = Path::new(&output);
    assert!(
        output.starts_with(root.parent().unwrap().join(".build/deployment-controller")),
        "Use this example's .build/deployment-controller Cargo target directory"
    );
    for parent in output.ancestors() {
        let metadata = fs::symlink_metadata(parent).unwrap();
        assert!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "Refuse linked build ancestry"
        );
    }
    let mut source = Sha256::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/records.rs",
        "src/transport.rs",
        "src/workflow.rs",
        "src/actors.rs",
        "src/oracles.rs",
        "src/storage.rs",
        "src/projected.rs",
    ] {
        let path = root.join(name);
        regular(&path);
        println!("cargo:rerun-if-changed={name}");
        source.update(name.as_bytes());
        source.update([0]);
        source.update(fs::read(path).unwrap());
        source.update([0]);
    }
    let mut declarations = String::new();
    for module in ["process", "state"] {
        let name = format!("source-links/{module}.rs");
        let link = root.join(&name);
        let metadata = fs::symlink_metadata(link.parent().unwrap()).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        let expected = format!(
            "../../../../greptimedb/docker-compose-cluster/deployment-controller/src/{module}.rs"
        );
        assert_eq!(fs::read_link(&link).unwrap(), Path::new(&expected));
        let target = link
            .parent()
            .unwrap()
            .join(&expected)
            .canonicalize()
            .unwrap();
        let repository = root.parent().unwrap().parent().unwrap().parent().unwrap();
        assert_eq!(
            target,
            repository.join(format!(
                "greptimedb/docker-compose-cluster/deployment-controller/src/{module}.rs"
            ))
        );
        regular(&target);
        println!("cargo:rerun-if-changed={}", link.display());
        println!("cargo:rerun-if-changed={}", target.display());
        let bytes = fs::read(&target).unwrap();
        source.update(name.as_bytes());
        source.update([0]);
        source.update(&bytes);
        source.update([0]);
        let materialized = output.join(format!("{module}.rs"));
        let mode = materialize_source(&materialized, &target, &bytes);
        println!(
            "cargo:rustc-env=SUPERVISION_{}_MATERIALIZATION={mode}",
            module.to_uppercase()
        );
        declarations += &format!("#[path = {:?}] mod {module};\n", materialized);
    }
    materialize(&output.join("supervision.rs"), declarations.as_bytes());
    println!(
        "cargo:rustc-env=QDRANT_CONTROLLER_SOURCE={:x}",
        source.finalize()
    );
}
