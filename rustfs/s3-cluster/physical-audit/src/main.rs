use std::io::{self, Write};
fn run() -> rustfs_physical_audit::Result<()> {
    if env!("AUDIT_SOURCE_SHA256") != rustfs_physical_audit::SOURCE_SHA256 {
        return Err("compiled audit objects differ".into());
    }
    let arguments = std::env::args().collect::<Vec<_>>();
    if arguments.len() == 2 && arguments[1] == "--source-sha256" {
        let mut output = io::stdout().lock();
        writeln!(output, "{}", rustfs_physical_audit::SOURCE_SHA256)?;
        output.flush()?;
        return Ok(());
    }
    if arguments.len() != 3 {
        return Err("usage: rustfs-physical-audit MODE DISKS < REQUEST.json".into());
    }
    let request: serde_json::Value = serde_json::from_reader(io::stdin().lock())?;
    let result = rustfs_physical_audit::dispatch(
        &arguments[1],
        std::path::Path::new(&arguments[2]),
        &request,
    )?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("rustfs-physical-audit: {error}");
        std::process::exit(1);
    }
}
