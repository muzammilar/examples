//! Replay common measurement windows through the shared resource reducer.
use super::{
    BACKENDS, SIGNALS, Timestamp, field, files, invalid, iso, name, open_evidence, optional_dir,
    parse, read_bytes, required_bytes, stamp, text,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::Command,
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

pub(super) fn report(root: &Path, python: &str, path: &Path) -> io::Result<Value> {
    let scripts = root.join("scripts");
    if !optional_dir(&scripts)? {
        return Err(invalid("Missing resource reducer directory"));
    }
    let helper = scripts.join("resource_report.py");
    // The other report entry points still use this version of the shared reducer.
    required_bytes(&helper)?;
    let result = Command::new(python).arg(&helper).arg(path).output()?;
    if !result.status.success() {
        return Err(invalid(format!(
            "Resource reduction failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    parse(path, &result.stdout)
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
    root: &Path,
    results: &Path,
    python: &str,
    stream: &Path,
    data: &[u8],
    header: &Value,
    measured: &mut [Value],
) -> io::Result<()> {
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
        let summary = report(root, python, &path)?;
        let elapsed = (slice.high - slice.low)
            .num_microseconds()
            .ok_or_else(|| invalid("Resource duration overflow"))?;
        measured[slice.index]["measured_resources"][slice.backend] = json!({"common_window_s":elapsed as f64 / 1e6,"summary":summary,
          "scope":"Intersection of both actors' measured windows; native Docker counter sample intervals exclude unsampled edges; no setup, warmup or fenced full readback"});
    }
    Ok(())
}

pub(super) fn windows(
    root: &Path,
    results: &Path,
    python: &str,
    measured: &mut [Value],
) -> io::Result<Vec<Value>> {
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
            measured_resources(root, results, python, &stream, &data, &header, measured)?;
        }
        if ["query-case", "batch-case", "benchmark-case"]
            .into_iter()
            .any(used)
        {
            summaries.push(report(root, python, &stream)?);
        }
    }
    Ok(summaries)
}
