//! Verify saved ZFS recovery evidence without contacting Docker or a guest.
mod case;
mod cohort;
mod resources;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

const LIMIT: u64 = 32 * 1024 * 1024;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason.into())
}

fn file(path: &Path) -> io::Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => File::open(path).map(Some),
        Ok(_) => Err(invalid(format!(
            "Expected a regular evidence file: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn require_dir(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid(format!(
            "Expected a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn owned_directory(root: &Path, input: &Path, area: &str) -> io::Result<PathBuf> {
    let owned = root.join(area);
    let path = root.join(input);
    let relative = path
        .strip_prefix(&owned)
        .map_err(|_| invalid(format!("Select a directory inside {area}/")))?;
    require_dir(&owned)?;
    let mut verified = owned;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(invalid("Use a canonical evidence path"));
        };
        verified.push(name);
        require_dir(&verified)?;
    }
    Ok(verified)
}

fn optional_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Expected a real directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn entries(path: &Path) -> io::Result<Vec<PathBuf>> {
    if !optional_directory(path)? {
        return Ok(Vec::new());
    }
    let mut values = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".") {
            values.push(entry.path());
        }
    }
    values.sort();
    Ok(values)
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let Some(file) = file(path)? else {
        return Ok(None);
    };
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(invalid(format!(
            "Oversized evidence file: {}",
            path.display()
        )));
    }
    Ok(Some(data))
}

fn parse<T: DeserializeOwned>(data: &[u8], path: &Path) -> io::Result<T> {
    serde_json::from_slice(data).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

fn required_bytes(path: &Path) -> io::Result<Vec<u8>> {
    read_bytes(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))
}

fn required<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    parse(&required_bytes(path)?, path)
}

fn optional(path: &Path) -> io::Result<Value> {
    read_bytes(path)?
        .map(|data| parse(&data, path))
        .transpose()
        .map(|v| v.unwrap_or(Value::Null))
}

fn read_rows<T: DeserializeOwned>(data: &[u8], path: &Path) -> io::Result<Vec<T>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    data.strip_suffix(b"\n")
        .unwrap_or(data)
        .split(|byte| *byte == b'\n')
        .map(|line| parse(line, path))
        .collect()
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| invalid(format!("Missing {name}")))
}

fn number(value: &Value, name: &str) -> io::Result<u64> {
    field(value, name)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn select(value: &Value, fields: &[&str]) -> io::Result<Map<String, Value>> {
    fields
        .iter()
        .map(|name| Ok(((*name).into(), field(value, name)?.clone())))
        .collect()
}

fn hex_digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn hash_file(file: &mut File) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut count = 0_u64;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        count += size as u64;
        hash.update(&buffer[..size]);
    }
    Ok((count, format!("{:x}", hash.finalize())))
}

fn publish(root: &Path, value: &Value) -> io::Result<()> {
    let report_dir = root.join("reports");
    require_dir(&report_dir)?;
    let target = report_dir.join("OBSERVER_RESULTS.json");
    let metadata = file(&target)?.map(|file| file.metadata()).transpose()?;
    let mut temporary = tempfile::NamedTempFile::new_in(&report_dir)?;
    serde_json::to_writer_pretty(&mut temporary, value).map_err(io::Error::other)?;
    writeln!(temporary)?;
    if let Some(metadata) = metadata {
        temporary
            .as_file()
            .set_permissions(metadata.permissions())?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(target).map_err(io::Error::other)?;
    File::open(report_dir)?.sync_all()
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let root = env::current_dir()?;
    if let [mode, run] = args.as_slice()
        && mode == "--resources"
    {
        return resources::cli(&root, Path::new(run));
    }
    let [results] = args.as_slice() else {
        return Err(invalid(
            "Usage: zfs-recovery-report RESULTS_DIR | --resources RUN_DIR",
        ));
    };
    let results = owned_directory(&root, Path::new(results), "results")?;
    let source = env::var_os("SOURCE_ROOT")
        .filter(|root| !root.is_empty())
        .map(|path| owned_directory(&root, Path::new(&path), ".build"))
        .transpose()?;
    let report = cohort::summarize(
        &results,
        source.as_deref().unwrap_or(&root),
        source.is_some(),
    )?;
    let timestamp =
        DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Micros, false);
    let mut report = Value::Object(report);
    let mut executable = File::open(env::current_exe()?)?;
    report["published_at_utc"] = timestamp.into();
    report["publisher_sha256"] = hash_file(&mut executable)?.1.into();
    if source.is_some() {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &report).map_err(io::Error::other)?;
        writeln!(stdout)
    } else {
        publish(&root, &report)
    }
}

#[cfg(test)]
mod tests;
