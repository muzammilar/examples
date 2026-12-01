mod policy;

use std::io::{self, Read, Write};

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--source-sha256"] {
        println!("{}", env!("OPERATION_SOURCE_SHA256"));
        return io::stdout().flush();
    }
    if !args.is_empty() {
        return Err(io::Error::other(
            "Expected one operation evidence request on stdin",
        ));
    }
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    io::stdin().take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("Operation evidence exceeds 16 MiB"));
    }
    let request = serde_json::from_slice(&bytes)?;
    let result = policy::check(&request)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &result)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
