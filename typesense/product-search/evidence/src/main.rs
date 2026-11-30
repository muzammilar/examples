//! Read retained witnesses without changing files or contacting Typesense.
mod history;
mod report;
mod topology;
mod traffic;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| invalid(format!("missing {name}")).into())
}

fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| invalid(format!("expected string {name}")).into())
}

fn count(value: &Value, name: &str) -> Result<u64> {
    field(value, name)?
        .as_u64()
        .ok_or_else(|| invalid(format!("expected nonnegative integer {name}")).into())
}

fn seconds(value: &Value, name: &str) -> Result<f64> {
    field(value, name)?
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| invalid(format!("expected finite number {name}")).into())
}

fn directories(path: &Path) -> Result<()> {
    for parent in path
        .ancestors()
        .filter(|value| !value.as_os_str().is_empty())
    {
        if !fs::symlink_metadata(parent)?.is_dir() {
            return Err(invalid(format!("expected real directory: {}", parent.display())).into());
        }
    }
    Ok(())
}

fn open(path: &Path) -> Result<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid(format!(
            "expected regular evidence file: {}",
            path.display()
        ))
        .into());
    }
    Ok(fs::File::open(path)?)
}

fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(BufReader::new(open(path)?))?)
}

fn named_directories(root: &Path, prefix: &str) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(prefix.as_bytes())
        {
            if !entry.file_type()?.is_dir() {
                return Err(invalid(format!(
                    "expected case directory: {}",
                    entry.path().display()
                ))
                .into());
            }
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn journal<T: DeserializeOwned>(
    path: &Path,
    mut accept: impl FnMut(T) -> Result<()>,
) -> Result<Option<String>> {
    const MAX_LINE: u64 = 1024 * 1024;
    let file = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(info) if info.is_file() => fs::File::open(path)?,
        Ok(_) => {
            return Err(invalid(format!("expected regular journal: {}", path.display())).into());
        }
    };
    let mut input = BufReader::new(file);
    let mut bytes = Vec::new();
    let mut hash = Sha256::new();
    let mut line = 0;
    loop {
        bytes.clear();
        let length = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut bytes)?;
        if length == 0 {
            return Ok(Some(format!("{:x}", hash.finalize())));
        }
        line += 1;
        if length as u64 > MAX_LINE || !bytes.ends_with(b"\n") {
            return Err(invalid(format!(
                "oversized or incomplete durable journal: {}:{line}",
                path.display()
            ))
            .into());
        }
        hash.update(&bytes);
        if bytes != b"\n" {
            let row = serde_json::from_slice(&bytes)
                .map_err(|error| invalid(format!("{}:{line}: {error}", path.display())))?;
            accept(row)?;
        }
    }
}

fn mode(value: &str) -> Result<&str> {
    match value {
        "single" | "cluster" | "sharded" => Ok(value),
        _ => Err(invalid("mode must be single, cluster or sharded").into()),
    }
}

fn request_input() -> Result<Vec<u8>> {
    const MAX_REQUEST: usize = 32 * 1024 * 1024;
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut input)?;
    if input.len() > MAX_REQUEST {
        return Err(invalid("evidence request exceeds 32 MiB").into());
    }
    Ok(input)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let value = match args.as_slice() {
        [flag] if flag == "--source-sha256" => {
            println!("{}", env!("EVIDENCE_SOURCE_SHA256"));
            return Ok(());
        }
        [command, root, selected] if command == "history" => {
            let history = history::History::collect(Path::new(root), mode(selected)?)?;
            json!({"history": history.receipt(), "last_version": history.last_version})
        }
        [command, case] if command == "traffic" => traffic::summarize(Path::new(case))?,
        [command, root, selected, corpus] if command == "report" => {
            report::reduce(Path::new(root), mode(selected)?, Path::new(corpus))?
        }
        [command, selected, checkout] if command == "topology" => {
            topology::evaluate(mode(selected)?, checkout, &request_input()?)?
        }
        [command] if command == "validate-proof" => {
            let request: Value = serde_json::from_slice(&request_input()?)?;
            let rows: Vec<u64> = serde_json::from_value(field(&request, "rows")?.clone())?;
            report::validate_proof(field(&request, "fixture")?, field(&request, "floor")?, field(&request, "proof")?, &rows)?;
            Value::Null
        }
        _ => return Err(invalid("usage: typesense-evidence history ROOT MODE | traffic CASE | report ROOT MODE CORPUS | topology MODE CHECKOUT | validate-proof").into()),
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &value)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}
