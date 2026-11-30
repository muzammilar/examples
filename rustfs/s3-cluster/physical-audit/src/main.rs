use std::io::{self, Read, Write};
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
        return Err(
            "usage: rustfs-physical-audit MODE DISKS | --health MODE < REQUEST.json".into(),
        );
    }
    let result = if arguments[1] == "--health" {
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut body = Vec::new();
        io::stdin().lock().take(LIMIT + 1).read_to_end(&mut body)?;
        if body.len() as u64 > LIMIT {
            return Err("native health request exceeds 16 MiB".into());
        }
        rustfs_physical_audit::health::dispatch(&arguments[2], &serde_json::from_slice(&body)?)?
    } else {
        let request = serde_json::from_reader(io::stdin().lock())?;
        rustfs_physical_audit::dispatch(
            &arguments[1],
            std::path::Path::new(&arguments[2]),
            &request,
        )?
    };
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
