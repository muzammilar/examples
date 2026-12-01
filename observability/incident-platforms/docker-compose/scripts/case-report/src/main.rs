//! Curate a retained platform case without starting its services or editing its source evidence.
mod custody;
mod history;
mod live;

use chrono::{DateTime, FixedOffset};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

type Result<T> = io::Result<T>;
type Stamp = DateTime<FixedOffset>;
const LIMIT: u64 = 32 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn regular(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if (directory && meta.is_dir()) || (!directory && meta.is_file()) => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Unexpected evidence path type: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    if !regular(path, false)? {
        return Ok(None);
    }
    let mut raw = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(invalid(format!("Oversized evidence: {}", path.display())));
    }
    Ok(Some(raw))
}

fn required_bytes(path: &Path) -> Result<Vec<u8>> {
    bytes(path)?.ok_or_else(|| invalid(format!("Missing evidence: {}", path.display())))
}

fn parse(path: &Path, raw: &[u8]) -> Result<Value> {
    serde_json::from_slice(raw).map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn load(path: &Path) -> Result<Value> {
    parse(path, &required_bytes(path)?)
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| invalid(format!("Missing {key}")))
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    field(value, key)?
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid {key}")))
}

fn uint(value: &Value, key: &str) -> Result<u64> {
    field(value, key)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Invalid {key}")))
}

fn sha256(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn relative<'a>(path: &'a Path, root: &Path) -> Result<&'a str> {
    path.strip_prefix(root)
        .map_err(io::Error::other)?
        .to_str()
        .ok_or_else(|| invalid("Evidence path must be UTF-8"))
}

fn name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Evidence name must be UTF-8"))
}

fn discover(root: &Path, names: &[&str]) -> Result<Vec<PathBuf>> {
    if !regular(root, true)? {
        return Ok(Vec::new());
    }
    let mut pending = vec![root.to_owned()];
    let mut paths = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in directory.read_dir()? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(invalid(format!(
                    "Unexpected linked evidence: {}",
                    entry.path().display()
                )));
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if names.iter().any(|name| entry.file_name() == *name) {
                paths.push(entry.path());
            }
        }
    }
    paths.sort();
    Ok(paths)
}

fn readbacks(
    root: &Path,
    paths: &[PathBuf],
    fixture: &Value,
    backend: &str,
) -> Result<Map<String, Value>> {
    let mut reports = Map::new();
    for path in paths {
        let raw = required_bytes(path)?;
        let mut report = parse(path, &raw)?;
        if &report["fixture"] != fixture || report["backend"] != backend {
            continue;
        }
        history::compact_ids(&mut report)?;
        report["raw_report_sha256"] = sha256(&raw).into();
        reports.insert(relative(path, root)?.into(), report);
    }
    Ok(reports)
}

fn resources(root: &Path, paths: &str, kind: &str, window: history::Window) -> Result<Vec<Value>> {
    let mut reports = Vec::new();
    for input in paths.split_ascii_whitespace() {
        let path = Path::new(input);
        if path.parent() != Some(Path::new("results")) {
            return Err(invalid("Use results/resources-<run>.jsonl for RESOURCES"));
        }
        let path = root.join(path);
        let raw = required_bytes(&path)?;
        history::resource_window(&path, &raw, kind, window)?;
        reports.push(docker_resource_reducer::reduce(
            &path,
            raw.as_slice(),
            Some("live-publish:,fault:,recovery:"),
        )?);
    }
    Ok(reports)
}

fn platform_receipts(case: &Path, summary: &mut Value) -> Result<()> {
    for name in [
        "status.json",
        "source.json",
        "monolith-recovery.json",
        "native-collector-recovery.json",
        "disk-before-ingest.json",
        "disk-after-actors.json",
        "disk-post-failure-audit.json",
    ] {
        let path = case.join(name);
        if let Some(raw) = bytes(&path)? {
            summary[name] = parse(&path, &raw)?;
        }
    }
    for name in ["monolith-killed.json", "native-collector-killed.json"] {
        let path = case.join(name);
        if let Some(raw) = bytes(&path)? {
            let kill = parse(&path, &raw)?;
            summary["proven_fault"] = json!({
                "state": field(&kill,"State")?,
                "image": field(&kill,"Image")?,
                "reference": field(field(&kill,"Config")?,"Image")?,
                "mounts": field(&kill,"Mounts")?,
            });
            break;
        }
    }
    if let Some(raw) = bytes(&case.join("failure.txt"))? {
        summary["failure"] = String::from_utf8(raw).map_err(io::Error::other)?.into();
    }
    Ok(())
}

fn case_id(run: &str) -> bool {
    run.len() == 32
        && run
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn verify_fixture(results: &Path, run: &str, kind: &str, fixture: &Value) -> Result<()> {
    let source = text(fixture, "run")?;
    if source == run {
        return Ok(());
    }
    // Healthy profiles intentionally share one exact logical dataset across separate invocations.
    if kind == "healthy" && case_id(source) {
        let plan = results.join("corpus-plan.json");
        if let Some(raw) = bytes(&plan)?
            && &parse(&plan, &raw)?["fixture"] == fixture
        {
            return Ok(());
        }
        let origin = results.join("cases").join(source);
        if regular(&origin, true)? && load(&origin.join("fixture.json"))? == *fixture {
            return Ok(());
        }
    }
    Err(invalid(
        "Case and fixture IDs differ without a matching shared healthy corpus",
    ))
}

fn case_summary(root: &Path, results: &Path, case: &Path, run: &str, paths: &str) -> Result<Value> {
    let metadata = load(&case.join("case.json"))?;
    let backend = text(&metadata, "backend")?;
    if !matches!(backend, "openobserve" | "clickstack" | "signoz" | "grafana") {
        return Err(invalid("Unsupported retained platform"));
    }
    let fixture = load(&case.join("fixture.json"))?;
    let kind = text(&metadata, "kind")?;
    verify_fixture(results, run, kind, &fixture)?;
    let mut report = json!({"case": run, "metadata": metadata, "fixture": fixture});
    platform_receipts(case, &mut report)?;
    let passed = match report.get("status.json") {
        None => false,
        Some(status) => field(status, "common_projection_passed")?
            .as_bool()
            .ok_or_else(|| invalid("Invalid platform verdict"))?,
    };
    let producer = case.join(backend);
    let found = discover(case, &["requests.jsonl", "readback.json"])?;
    let (journals, mut paths_readback): (Vec<_>, Vec<_>) = found.into_iter().partition(|path| {
        path.file_name()
            .is_some_and(|name| name == "requests.jsonl")
    });
    let queue = metadata
        .get("service")
        .and_then(Value::as_str)
        .is_some_and(|service| service.ends_with("-persistent-queue"));
    if !queue {
        paths_readback.extend(discover(
            &results.join("restart-audits"),
            &["readback.json"],
        )?);
    }
    let evidence = history::summarize(root, &journals)?;
    history::verify_fence(&producer, root, &evidence.witnesses, passed)?;
    let readbacks = readbacks(root, &paths_readback, &fixture, backend)?;
    if passed {
        history::verify_readback(&producer, root, &evidence.witnesses, &readbacks)?;
    }
    report["readbacks"] = readbacks.into();
    report["raw_witnesses"] = evidence.witnesses.into();
    report["source_batches"] = evidence.batches.into();
    let observations = resources(root, paths, kind, evidence.window)?;
    if !observations.is_empty() {
        report["resources"] = observations.into();
    }
    let reader = producer.join("reader");
    if regular(&producer, true)? && regular(&reader, true)? {
        let path = reader.join("reads.jsonl");
        if let Some(raw) = bytes(&path)? {
            report["live_reader"] = history::reader(&path, &raw)?;
        }
    }
    Ok(report)
}

fn publish(root: &Path, run: &str, resources: &str) -> Result<PathBuf> {
    if !case_id(run) {
        return Err(invalid("Expected a preserved case ID"));
    }
    let results = root.join("results");
    let cases = results.join("cases");
    let case = cases.join(run);
    for path in [&results, &cases, &case] {
        if !regular(path, true)? {
            return Err(invalid(format!(
                "Missing case directory: {}",
                path.display()
            )));
        }
    }
    let report = case_summary(root, &results, &case, run, resources)?;
    let output = results.join("reports");
    if !regular(&output, true)? {
        fs::create_dir(&output)?;
    }
    let target = output.join(format!("{run}.json"));
    if let Some(raw) = bytes(&target)?
        && parse(&target, &raw)? == report
    {
        return Ok(target);
    }
    let mut staged = tempfile::NamedTempFile::new_in(&output)?;
    serde_json::to_writer_pretty(&mut staged, &report).map_err(io::Error::other)?;
    writeln!(staged)?;
    staged.as_file().sync_all()?;
    staged.persist(&target).map_err(io::Error::other)?;
    File::open(output)?.sync_all()?;
    Ok(target)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let root = env::current_dir()?;
    let value = match args.as_slice() {
        [mode] if mode == "--source-sha256" => {
            let mut output = io::stdout().lock();
            writeln!(output, "{}", env!("CUSTODY_SOURCE_SHA256"))?;
            output.flush()?;
            return Ok(());
        }
        [mode] if mode == "--custody" => {
            let mut raw = Vec::new();
            io::stdin().take(LIMIT + 1).read_to_end(&mut raw)?;
            if raw.len() as u64 > LIMIT {
                return Err(invalid("Custody request too large"));
            }
            custody::check(
                &root,
                &serde_json::from_slice(&raw).map_err(io::Error::other)?,
            )?
        }

        [mode, directory, cutoff] if mode == "--live-ready" => {
            json!(live::ready(&root, Path::new(directory), cutoff)?)
        }
        [mode, directory] if mode == "--fence" => live::fence(&root, Path::new(directory))?,
        [run, paths] => {
            println!("{}", publish(&root, run, paths)?.display());
            return Ok(());
        }
        _ => {
            return Err(invalid(
                "Expected CASE RESOURCES | --live-ready DIRECTORY CUTOFF | --fence DIRECTORY",
            ));
        }
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &value).map_err(io::Error::other)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests;
