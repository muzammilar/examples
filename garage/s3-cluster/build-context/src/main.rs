//! Materialize the declared tracked sources; never delete through a linked path.
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

type Result<T> = io::Result<T>;
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
fn unlinked(path: &Path, missing: bool) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(info) if info.file_type().is_symlink() => {
                return Err(invalid(format!(
                    "Refuse linked source/build ancestry: {}",
                    current.display()
                )));
            }
            Ok(info) if current != path && !info.is_dir() => {
                return Err(invalid("Source/build ancestor is not a directory"));
            }
            Ok(_) => {}
            Err(error) if missing && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
fn regular(path: &Path) -> Result<()> {
    unlinked(path, false)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid(format!(
            "Expected regular build input: {}",
            path.display()
        )));
    }
    Ok(())
}
fn declared_link(root: &Path, alias: &str, relative: &str, expected: &Path) -> Result<PathBuf> {
    let path = root.join(alias);
    unlinked(
        path.parent()
            .ok_or_else(|| invalid("Missing source parent"))?,
        false,
    )?;
    if fs::read_link(&path)? != Path::new(relative) {
        return Err(invalid(
            "Source link differs from its declared tracked target",
        ));
    }
    unlinked(expected, false)?;
    if path.canonicalize()? != expected.canonicalize()? {
        return Err(invalid(
            "Source link escaped the declared repository source",
        ));
    }
    Ok(expected.to_owned())
}
struct Input {
    name: &'static str,
    source: PathBuf,
    link: bool,
}

const SHARED: &[&str] = &[
    "garage_audit.py",
    "proxy_audit.py",
    "requirements.txt",
    "run_state.py",
    "rustfs_admin.py",
    "rustfs_audit.py",
    "seaweed_audit.py",
    "seaweed_bytes.py",
    "test_workload.py",
    "workload.py",
];
const LOCAL: &[(&str, &str)] = &[
    ("traffic.py", "scripts/traffic.py"),
    ("storage_usage.py", "scripts/storage_usage.py"),
    ("test_traffic.py", "tests/test_traffic.py"),
    ("test_reader.py", "tests/test_reader.py"),
    ("witness.py", "scripts/witness.py"),
    ("placement.py", "scripts/placement.py"),
    ("replica_audit.py", "scripts/replica_audit.py"),
    ("test_placement.py", "tests/test_placement.py"),
    ("audit-requirements.txt", "audit-requirements.txt"),
    ("Dockerfile", "docker/Dockerfile.tools"),
];

fn inputs(root: &Path) -> Result<Vec<Input>> {
    let repository = root
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("Missing repository"))?;
    let shared = declared_link(
        root,
        "s3-workload",
        "../../object-storage/client",
        &repository.join("object-storage/client"),
    )?;
    let mut plan = Vec::new();
    for &name in SHARED {
        let source = shared.join(name);
        regular(&source)?;
        plan.push(Input {
            name,
            source,
            link: true,
        });
    }
    for &(name, relative) in LOCAL {
        let source = root.join(relative);
        regular(&source)?;
        plan.push(Input {
            name,
            source,
            link: false,
        });
    }
    for (name, alias, target, relative) in [
        (
            "test_multipart.py",
            "tests/test_multipart.py",
            "object-storage/multipart-workload/test_protocol.py",
            "../../../object-storage/multipart-workload/test_protocol.py",
        ),
        (
            "multipart_workload.py",
            "multipart-workload/main.py",
            "object-storage/multipart-workload/main.py",
            "../../../object-storage/multipart-workload/main.py",
        ),
    ] {
        let source = declared_link(root, alias, relative, &repository.join(target))?;
        regular(&source)?;
        plan.push(Input {
            name,
            source,
            link: false,
        });
    }
    Ok(plan)
}
fn generated_tree(path: &Path) -> Result<()> {
    unlinked(path, false)?;
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid("Expected generated context directory"));
    }
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_dir() {
            generated_tree(&path)?;
        } else if !kind.is_file() {
            return Err(invalid("Linked/special generated context entry"));
        }
    }
    Ok(())
}
fn prepare(root: &Path) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let plan = inputs(&root)?; // Validate every source before replacing generated bytes.
    let build = root.join(".build");
    let target = build.join("tools");
    unlinked(&target, true)?;
    fs::create_dir_all(&build)?;
    if build.canonicalize()? != build {
        return Err(invalid("Generated context escaped example build space"));
    }
    if target.exists() {
        generated_tree(&target)?;
        fs::remove_dir_all(&target)?;
    }
    fs::create_dir(&target)?;
    for input in plan {
        let output = target.join(input.name);
        if !input.link || fs::hard_link(&input.source, &output).is_err() {
            fs::copy(input.source, output)?;
        }
    }
    Ok(target)
}
fn main() {
    let result = env::current_dir().and_then(|root| prepare(&root));
    match result {
        Ok(path) => println!("Prepared {}", path.display()),
        Err(error) => {
            eprintln!("garage-build-context: {error}");
            std::process::exit(1);
        }
    }
}
#[cfg(test)]
mod tests;
