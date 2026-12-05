mod config;
mod lab;
mod operations;
mod process;
mod state;
type NativeResult<T> = Result<T, Box<dyn std::error::Error>>;
mod policy;
use std::io::{self, Read, Write};
fn check_source(root: &std::path::Path) -> NativeResult<()> {
    use sha2::{Digest, Sha256};
    if root
        != std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or("Missing example root")?
    {
        return Err("Controller belongs to another checkout".into());
    }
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
        let path = root.join("deployment-controller").join(name);
        state::real_tree(path.parent().ok_or("Missing source parent")?, false)?;
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Unowned controller source".into());
        }
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(std::fs::read(path)?);
        hash.update([0]);
    }
    if format!("{:x}", hash.finalize()) != env!("CONTROLLER_SOURCE_SHA256") {
        return Err("Stale controller executable; rebuild".into());
    }
    Ok(())
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() == 3 && args[0] == "check-bootstrap" {
        let root = std::path::Path::new(&args[1]);
        check_source(root).map_err(|e| e.to_string())?;
        lab::check_bootstrap(root, &args[2]).map_err(|e| e.to_string())?;
    } else if args.len() == 4 && args[0] == "case" {
        let root = std::path::Path::new(&args[2]);
        check_source(root).map_err(|e| e.to_string())?;
        operations::run(root, &args[3], &args[1]).map_err(|e| e.to_string())?;
    } else if args.len() == 2 && args[0] == "configure" {
        check_source(std::path::Path::new(&args[1])).map_err(|e| e.to_string())?;
        lab::configure(std::path::Path::new(&args[1])).map_err(|e| e.to_string())?;
    } else if args == ["--source-sha256"] {
        println!("{}", env!("CONTROLLER_SOURCE_SHA256"));
    } else if args.len() == 1 {
        let mut bytes = Vec::new();
        io::stdin()
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 4 * 1024 * 1024 || bytes.contains(&0) {
            return Err("Invalid controller request framing".into());
        }
        let request: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let value = if args[0] == "ack-window" {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .ok_or("Missing example root")?;
            check_source(root).map_err(|e| e.to_string())?;
            let path = std::path::Path::new(request["path"].as_str().ok_or("Missing writer path")?);
            if !(path.starts_with(root.join("results")) || path.starts_with(root.join(".build")))
                || path.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
            {
                return Err("Writer path escaped example".into());
            }
            let (rows, first) = operations::acknowledgement_window(
                path,
                request["started_at"].as_str().ok_or("Missing start")?,
                request["finished_at"].as_str().ok_or("Missing finish")?,
            )
            .map_err(|e| e.to_string())?;
            serde_json::json!({"acknowledged_rows_during_hold":rows,"first_ack_after_injection_seconds":first})
        } else if args[0] == "config" {
            config::files()
        } else {
            policy::evaluate(&args[0], &request)?
        };
        println!(
            "{}",
            serde_json::to_string(&value).map_err(|e| e.to_string())?
        );
    } else {
        return Err("Expected a controller mode".into());
    }
    io::stdout().flush().map_err(|e| e.to_string())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
