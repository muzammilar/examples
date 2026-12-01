mod policy;
use std::io::{self, Read, Write};
fn execute() -> Result<(), String> {
    let mode = std::env::args().nth(1).ok_or("expected policy mode")?;
    let result = if mode == "source-sha256" {
        serde_json::json!(env!("QDRANT_RECOVERY_SOURCE"))
    } else if mode == "protocol" {
        serde_json::json!("qdrant-shard-recovery/1")
    } else {
        let mut bytes = Vec::new();
        io::stdin()
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 16 * 1024 * 1024 || bytes.contains(&0) {
            return Err("invalid or oversized policy request".into());
        }
        policy::check(&mode, &bytes)?
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result).map_err(|e| e.to_string())?;
    writeln!(output)
        .and_then(|()| output.flush())
        .map_err(|e| e.to_string())
}
fn main() {
    if let Err(error) = execute() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
