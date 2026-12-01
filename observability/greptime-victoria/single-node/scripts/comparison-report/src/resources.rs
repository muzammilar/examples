//! Replay common measurement windows through the shared resource reducer.
use super::{
    BACKENDS, SIGNALS, Timestamp, field, files, invalid, iso, name, open_evidence, optional_dir,
    parse, read_bytes, required_bytes, stamp, text,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

pub(super) fn stream_header(path: &Path) -> io::Result<Value> {
    const MAX_HEADER: u64 = 1024 * 1024;
    let stream = open_evidence(path)?.ok_or_else(|| invalid("Resource journal disappeared"))?;
    let mut header = Vec::new();
    BufReader::new(stream)
        .take(MAX_HEADER + 1)
        .read_until(b'\n', &mut header)?;
    if header.len() as u64 > MAX_HEADER {
        return Err(invalid(format!(
            "Oversized resource header: {}",
            path.display()
        )));
    }
    parse(path, &header)
}

pub(super) fn report(path: &Path) -> io::Result<Value> {
    report_inner(path, true)
}

// Legacy Python streams had no terminal seal. New native streams must prove the
// entire counter file and successful controller/capture completion before reuse.
fn observer_seal(
    path: &Path,
    header: &Value,
) -> io::Result<Option<(std::path::PathBuf, Vec<u8>, String)>> {
    let Some(observer) = header.get("observer") else {
        if let Some(run) = header["run_id"].as_u64() {
            let receipt = path.with_file_name(format!("resource-observation-{run}.json"));
            match fs::symlink_metadata(receipt) {
                Ok(_) => {
                    return Err(invalid(
                        "Native observer receipt has no matching source header",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        return Ok(None);
    };
    for ancestor in path.ancestors() {
        if fs::symlink_metadata(ancestor).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(invalid("Linked native observer stream ancestry"));
        }
    }
    let run = header["run_id"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid observer run ID"))?;
    if path.file_name().and_then(|s| s.to_str()) != Some(format!("resources-{run}.jsonl").as_str())
        || !observer.is_object()
    {
        return Err(invalid("Native observer stream identity differs"));
    }
    for field in ["source_sha256", "binary_sha256"] {
        let hash = text(observer, field)?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(invalid("Invalid native observer source identity"));
        }
    }
    let receipt_path = path.with_file_name(format!("resource-observation-{run}.json"));
    let bytes = required_bytes(&receipt_path)?;
    let receipt = parse(&receipt_path, &bytes)?;
    if receipt["run_id"] != header["run_id"]
        || receipt["observer"] != *observer
        || receipt["complete"] != true
        || receipt["controller_exit_code"].as_u64() != Some(0)
        || !receipt["interrupted_by"].is_null()
        || !receipt["collector_error"].is_null()
    {
        return Err(invalid(
            "Incomplete native resource observation; preserve diagnostics",
        ));
    }
    Ok(Some((
        receipt_path,
        bytes,
        text(&receipt, "stream_sha256")?.into(),
    )))
}

fn file_stamp(meta: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}
fn check_observer(
    path: &Path,
    file: &mut File,
    header: &Value,
) -> io::Result<Option<(std::path::PathBuf, Vec<u8>)>> {
    let Some((receipt, bytes, expected)) = observer_seal(path, header)? else {
        return Ok(None);
    };
    file.rewind()?;
    let mut digest = Sha256::new();
    io::copy(file, &mut digest)?;
    if format!("{:x}", digest.finalize()) != expected {
        return Err(invalid(
            "Native observer counter stream changed after sealing",
        ));
    }
    Ok(Some((receipt, bytes)))
}

fn report_inner(path: &Path, sealed: bool) -> io::Result<Value> {
    let input = open_evidence(path)?.ok_or_else(|| invalid("Resource journal disappeared"))?;
    let before = file_stamp(&input.metadata()?);
    let mut check = input.try_clone()?;
    // Header and reducer share this opened inode; seeking the clone rewinds both.
    let mut line = Vec::new();
    BufReader::new(&check)
        .take(1024 * 1024 + 1)
        .read_until(b'\n', &mut line)?;
    if line.len() > 1024 * 1024 {
        return Err(invalid("Oversized resource header"));
    }
    let header = parse(path, &line)?;
    let receipt = if sealed {
        check_observer(path, &mut check, &header)?
    } else {
        None
    };
    check.rewind()?;
    let mut report = docker_resource_reducer::reduce(path, BufReader::new(input), None)?;
    if file_stamp(&check.metadata()?) != before
        || file_stamp(&fs::symlink_metadata(path)?) != before
    {
        return Err(invalid("Resource stream changed during reduction"));
    }
    if let Some((path, bytes)) = receipt
        && required_bytes(&path)? != bytes
    {
        return Err(invalid(
            "Observer completion receipt changed during reduction",
        ));
    }
    if header.get("observer").is_some() {
        let commands = header["command"]
            .as_array()
            .ok_or_else(|| invalid("Missing native observer command"))?;
        let measured = commands.iter().any(|v| {
            v.as_str().is_some_and(|s| {
                [
                    "common-case",
                    "native-full-case",
                    "batch-case",
                    "query-case",
                    "benchmark-case",
                ]
                .contains(&s)
            })
        });
        if measured && report["actors"].as_array().is_none_or(Vec::is_empty) {
            return Err(invalid(
                "Native measured observation has no valid actor samples",
            ));
        }
    }
    report
        .as_object_mut()
        .ok_or_else(|| invalid("Expected resource report object"))?
        .remove("phase_prefix");
    Ok(report)
}

struct Window {
    index: usize,
    backend: &'static str,
    run: String,
    low: Timestamp,
    high: Timestamp,
    rows: Vec<Value>,
}

fn common_windows(measured: &[Value]) -> io::Result<BTreeMap<String, Window>> {
    let mut windows = BTreeMap::new();
    for (index, cell) in measured.iter().enumerate() {
        let run = text(field(cell, "case")?, "run")?;
        if run.len() != 32
            || !run
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("Invalid case ID for resource slice"));
        }
        for backend in BACKENDS {
            let [first, second] =
                SIGNALS.map(|signal| cell["signals"].get(format!("{backend}:{signal}")));
            let (Some(first), Some(second)) = (first, second) else {
                continue;
            };
            let low = stamp(text(first, "measurement_start")?)?
                .max(stamp(text(second, "measurement_start")?)?);
            let high = stamp(text(first, "measurement_end")?)?
                .min(stamp(text(second, "measurement_end")?)?);
            windows.insert(
                format!("measured-baseline:{run}:{backend}"),
                Window {
                    index,
                    backend,
                    run: run.to_owned(),
                    low,
                    high,
                    rows: Vec::new(),
                },
            );
        }
    }
    Ok(windows)
}

pub(super) fn preserve_slice(path: &Path, rows: &[Value]) -> io::Result<()> {
    if let Some(existing) = read_bytes(path)? {
        let written = existing
            .strip_suffix(b"\n")
            .unwrap_or(&existing)
            .split(|byte| *byte == b'\n')
            .map(|line| parse(path, line))
            .collect::<io::Result<Vec<_>>>()?;
        if written != rows {
            return Err(invalid(format!(
                "Existing resource slice differs from replay: {}",
                path.display()
            )));
        }
        return Ok(());
    }
    let directory = path
        .parent()
        .ok_or_else(|| invalid("Resource slice needs an owned directory"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    for row in rows {
        serde_json::to_writer(&mut temporary, row).map_err(io::Error::other)?;
        writeln!(temporary)?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(io::Error::other)?;
    File::open(directory)?.sync_all()
}

fn selected_slices(
    path: &Path,
    data: &[u8],
    header: &Value,
    measured: &[Value],
) -> io::Result<BTreeMap<String, Window>> {
    let mut windows = common_windows(measured)?;
    if windows.is_empty() {
        return Ok(windows);
    }
    let mut configurations = BTreeMap::new();
    for line in data
        .strip_suffix(b"\n")
        .unwrap_or(data)
        .split(|byte| *byte == b'\n')
    {
        let mut row = parse(path, line)?;
        if row["type"] == "environment" {
            continue;
        }
        let phase = text(&row, "phase")?.to_owned();
        let window = windows.get_mut(&phase);
        let selected = if let Some(window) = window.as_ref() {
            let time = stamp(text(&row, "utc")?)?;
            window.low <= time && time <= window.high
        } else {
            false
        };
        let actors = row
            .get_mut("actors")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Missing resource actors"))?;
        for actor in actors.iter() {
            if let Some(config) = actor.get("configuration") {
                configurations.insert(text(actor, "id")?.to_owned(), config.clone());
            }
        }
        if let Some(window) = window.filter(|_| selected) {
            if window.rows.is_empty() {
                let mut header = header.clone();
                header["measurement_scope"] = phase.into();
                header["common_start"] = iso(window.low).into();
                header["common_end"] = iso(window.high).into();
                window.rows.push(header);
            }
            for actor in actors {
                if let Some(configuration) = configurations.get(text(actor, "id")?) {
                    actor["configuration"] = configuration.clone();
                }
            }
            window.rows.push(row);
        }
    }
    windows.retain(|_, window| !window.rows.is_empty());
    Ok(windows)
}

fn prepare_directory(path: &Path) -> io::Result<()> {
    if !optional_dir(path)? {
        fs::create_dir(path)?
    }
    Ok(())
}

fn measured_resources(
    results: &Path,
    stream: &Path,
    data: &[u8],
    header: &Value,
    measured: &mut [Value],
) -> io::Result<()> {
    if header.get("observer").is_some() {
        let (_, _, expected) =
            observer_seal(stream, header)?.ok_or_else(|| invalid("Missing observer seal"))?;
        if format!("{:x}", Sha256::digest(data)) != expected
            || parse(
                stream,
                data.split(|b| *b == b'\n').next().unwrap_or_default(),
            )? != *header
        {
            return Err(invalid(
                "Observer slice input differs from its sealed stream",
            ));
        }
        let mut source =
            open_evidence(stream)?.ok_or_else(|| invalid("Missing native observer stream"))?;
        check_observer(stream, &mut source, header)?;
    }
    let slices = selected_slices(stream, data, header, measured)?;
    if slices.is_empty() {
        return Ok(());
    }
    let parent = results.join("resource-slices");
    prepare_directory(&parent)?;
    let window = stream
        .file_stem()
        .ok_or_else(|| invalid("Expected named resource journal"))?;
    let directory = parent.join(window);
    prepare_directory(&directory)?;
    for slice in slices.into_values() {
        let path = directory.join(format!("{}-{}.jsonl", slice.run, slice.backend));
        preserve_slice(&path, &slice.rows)?;
        // These rows were derived above from the checked complete parent stream.
        let summary = report_inner(&path, false)?;
        let elapsed = (slice.high - slice.low)
            .num_microseconds()
            .ok_or_else(|| invalid("Resource duration overflow"))?;
        measured[slice.index]["measured_resources"][slice.backend] = json!({"common_window_s":elapsed as f64 / 1e6,"summary":summary,
          "scope":"Intersection of both actors' measured windows; native Docker counter sample intervals exclude unsampled edges; no setup, warmup or fenced full readback"});
    }
    if header.get("observer").is_some() {
        let mut source =
            open_evidence(stream)?.ok_or_else(|| invalid("Missing native observer stream"))?;
        check_observer(stream, &mut source, header)?;
    }
    Ok(())
}

pub(super) fn windows(results: &Path, measured: &mut [Value]) -> io::Result<Vec<Value>> {
    let mut summaries = Vec::new();
    for stream in files(results)? {
        let filename = name(&stream)?;
        if !filename.starts_with("resources-") || !filename.ends_with(".jsonl") {
            continue;
        }
        let header = stream_header(&stream)?;
        let command = field(&header, "command")?
            .as_array()
            .ok_or_else(|| invalid("Missing recorded resource command"))?;
        let used = |verb| command.iter().any(|part| part.as_str() == Some(verb));
        if used("benchmark-case") {
            let data = required_bytes(&stream)?;
            measured_resources(results, &stream, &data, &header, measured)?;
        }
        if ["query-case", "batch-case", "benchmark-case"]
            .into_iter()
            .any(used)
        {
            summaries.push(report(&stream)?);
        }
    }
    Ok(summaries)
}

#[cfg(test)]
mod observer_tests {
    use super::*;
    #[test]
    fn only_new_observer_streams_require_success_and_exact_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = root.join("resources-1.jsonl");
        let receipt = root.join("resource-observation-1.json");
        let observer = json!({"source_sha256":"a".repeat(64),"binary_sha256":"b".repeat(64),"docker_endpoint":"unix:///owned.sock"});
        let mut header = json!({"type":"environment","run_id":1,"observer":observer,"command":["make","infrastructure"]});
        let raw = format!("{header}\n");
        fs::write(&path, &raw).unwrap();
        assert!(report(&path).is_err());
        let mut proof = json!({"run_id":1,"observer":observer,"stream_sha256":format!("{:x}",Sha256::digest(raw.as_bytes())),"complete":true,"controller_exit_code":0,"interrupted_by":null,"collector_error":null});
        fs::write(&receipt, proof.to_string()).unwrap();
        report(&path).unwrap();
        proof["complete"] = json!(false);
        fs::write(&receipt, proof.to_string()).unwrap();
        assert!(report(&path).is_err());
        proof["complete"] = json!(true);
        fs::write(&receipt, proof.to_string()).unwrap();
        fs::write(&path, format!("{raw}\n")).unwrap();
        assert!(report(&path).is_err());
        header["command"] = json!(["make", "benchmark-case"]);
        let measured = format!("{header}\n");
        proof["stream_sha256"] = json!(format!("{:x}", Sha256::digest(measured.as_bytes())));
        fs::write(&receipt, proof.to_string()).unwrap();
        fs::write(&path, measured).unwrap();
        assert!(
            report(&path)
                .unwrap_err()
                .to_string()
                .contains("no valid actor samples")
        );
        fs::write(&path, "{\"type\":\"environment\",\"run_id\":1}\n").unwrap();
        fs::remove_file(receipt).unwrap();
        report(&path).unwrap();
    }
}
