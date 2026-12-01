//! New captures require a complete, same-byte seal; old windows keep their fold.
use crate::{INPUT_LIMIT, invalid, retained::frozen_file};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek},
    path::{Path, PathBuf},
};

const PROJECT: &str = "obs-three-signal-incident";
#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Observer {
    source_sha256: String,
    binary_sha256: String,
    docker_endpoint: String,
    project: String,
    root: PathBuf,
    epoch_keys: bool,
}
#[derive(Deserialize)]
struct Header {
    run_id: u64,
    observer: Observer,
    command: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    run_id: u64,
    observer: Observer,
    stream_sha256: String,
    complete: bool,
    controller_exit_code: u64,
    interrupted_by: Value,
    collector_error: Value,
}
#[derive(Deserialize)]
struct Configuration {
    container_id: Option<String>,
    started_at: String,
}
#[derive(Deserialize)]
struct CpuUsage {
    total_usage: u64,
}
#[derive(Deserialize)]
struct Cpu {
    cpu_usage: CpuUsage,
}
#[derive(Deserialize)]
struct Memory {
    usage: u64,
}
#[derive(Deserialize)]
struct Counters {
    read: String,
    cpu_stats: Cpu,
    memory_stats: Memory,
    networks: Option<Value>,
}
#[derive(Deserialize)]
struct Actor {
    id: String,
    configuration: Option<Configuration>,
    counters: Option<Counters>,
}
#[derive(Deserialize)]
struct Row {
    phase: String,
    actors: Vec<Actor>,
}

fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn time(value: &str) -> io::Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).map_err(io::Error::other)
}
fn line(file: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take((INPUT_LIMIT + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > INPUT_LIMIT {
        return Err(invalid("Oversized resource row"));
    }
    Ok(bytes)
}
fn header(file: &mut File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    line(&mut BufReader::new(file))
}
fn receipt(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    frozen_file(root, path, |file| {
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            return Err(invalid("Oversized observer receipt"));
        }
        Ok(bytes)
    })
}
fn measured(command: &[String], root: &Path) -> io::Result<bool> {
    if command == ["comparison-resource-observer", "--observe-only"] {
        return Ok(true);
    }
    let prefix = [
        "make".to_owned(),
        "--directory".into(),
        root.to_string_lossy().into_owned(),
        "--file".into(),
        root.join("Makefile").to_string_lossy().into_owned(),
    ];
    if !command.starts_with(&prefix) || command.len() < 7 {
        return Err(invalid("Foreign native observer command"));
    }
    let target = command[5].as_str();
    if ![
        "infrastructure",
        "driver-case",
        "resume-case",
        "projection-case",
        "test-case",
        "correctness-case",
        "collector-case",
        "retained-case",
        "remove",
        "resume-experiment-case",
        "loki-retained-case",
        "loki-window-case",
    ]
    .contains(&target)
        || command.last().map(String::as_str)
            != Some("COMPOSE_PROJECT_NAME=obs-three-signal-incident")
        || command[6..command.len() - 1]
            .iter()
            .any(|s| !s.starts_with("PYTHON=") || s.len() == 7 || s.contains(['\n', '\0']))
    {
        return Err(invalid(
            "Unexpected native observer target or scope override",
        ));
    }
    Ok(!["infrastructure", "remove"].contains(&target))
}

#[derive(Default)]
struct Checked {
    epochs: BTreeMap<String, String>,
    boundaries: u64,
    gaps: u64,
    unavailable_network: BTreeMap<(String, String), u64>,
}
impl Checked {
    fn row(&mut self, bytes: &[u8], prefix: Option<&str>) -> io::Result<()> {
        let row: Row = serde_json::from_slice(bytes).map_err(io::Error::other)?;
        let selected =
            prefix.is_none_or(|parts| parts.split(',').any(|part| row.phase.starts_with(part)));
        let mut present = BTreeSet::new();
        for actor in row.actors {
            let Some(counters) = actor.counters else {
                if !hex(&actor.id, 64) || !present.insert(actor.id) {
                    return Err(invalid("Invalid or duplicate native gap actor"));
                }
                self.gaps += 1;
                continue;
            };
            let config = actor
                .configuration
                .ok_or_else(|| invalid("Native counters lack epoch configuration"))?;
            let id = config
                .container_id
                .ok_or_else(|| invalid("Native counters lack original Docker ID"))?;
            let key: (String, String) =
                serde_json::from_str(&actor.id).map_err(io::Error::other)?;
            if !hex(&id, 64)
                || key != (id.clone(), config.started_at.clone())
                || !present.insert(id.clone())
                || time(&counters.read)? < time(&config.started_at)?
            {
                return Err(invalid(
                    "Native counter epoch identity or read time differs",
                ));
            }
            if let Some(previous) = self.epochs.get(&id)
                && previous != &config.started_at
            {
                if time(&config.started_at)? <= time(previous)? {
                    return Err(invalid("Native counter epoch moved backwards"));
                }
                self.boundaries += 1;
            }
            self.epochs.insert(id.clone(), config.started_at.clone());
            if selected && counters.networks.is_none() {
                *self
                    .unavailable_network
                    .entry((id, config.started_at))
                    .or_default() += 1;
            }
            // Presence and integer widths are checked without converting raw
            // CPU/memory values; the unchanged reducer owns their arithmetic.
            let _ = (
                counters.cpu_stats.cpu_usage.total_usage,
                counters.memory_stats.usage,
            );
        }
        Ok(())
    }
}

fn native(root: &Path, path: &Path, prefix: Option<&str>) -> io::Result<Value> {
    frozen_file(root, path, |file| {
        let header: Header = serde_json::from_slice(&header(file)?).map_err(io::Error::other)?;
        let observer = &header.observer;
        if observer.root != root
            || observer.project != PROJECT
            || !observer.epoch_keys
            || !hex(&observer.source_sha256, 64)
            || !hex(&observer.binary_sha256, 64)
            || !observer.docker_endpoint.starts_with("unix:///")
            || observer.docker_endpoint.contains(['\n', '\0'])
            || path.file_name().and_then(|s| s.to_str())
                != Some(format!("resources-{}.jsonl", header.run_id).as_str())
        {
            return Err(invalid(
                "Native observer source/project/path identity differs",
            ));
        }
        let measured = measured(&header.command, root)?;
        let proof_path =
            path.with_file_name(format!("resource-observation-{}.json", header.run_id));
        let proof_bytes = receipt(root, &proof_path)?;
        let proof: Receipt = serde_json::from_slice(&proof_bytes).map_err(io::Error::other)?;
        if proof.run_id != header.run_id
            || proof.observer != *observer
            || !proof.complete
            || proof.controller_exit_code != 0
            || !proof.interrupted_by.is_null()
            || !proof.collector_error.is_null()
        {
            return Err(invalid("Incomplete or changed native resource observation"));
        }
        file.rewind()?;
        let mut input = BufReader::new(&mut *file);
        let mut hash = Sha256::new();
        let mut checked = Checked::default();
        let mut first = true;
        loop {
            let bytes = line(&mut input)?;
            if bytes.is_empty() {
                break;
            }
            if !bytes.ends_with(b"\n") {
                return Err(invalid("Interrupted native resource record"));
            }
            hash.update(&bytes);
            if !first {
                checked.row(&bytes, prefix)?;
            }
            first = false;
        }
        if format!("{:x}", hash.finalize()) != proof.stream_sha256 {
            return Err(invalid("Native counter bytes differ from completion seal"));
        }
        file.rewind()?;
        let mut report = docker_resource_reducer::reduce(path, BufReader::new(&mut *file), prefix)?;
        if measured && report["actors"].as_array().is_none_or(Vec::is_empty) {
            return Err(invalid(
                "Native measured observation has no valid actor samples",
            ));
        }
        for actor in report["actors"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing resource actors"))?
        {
            let config = &actor["configuration"];
            let key = (
                config["container_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                config["started_at"].as_str().unwrap_or_default().to_owned(),
            );
            if let Some(count) = checked.unavailable_network.get(&key) {
                for field in [
                    "counter_deltas",
                    "container_lifetime_counters_at_last_sample",
                ] {
                    if let Some(values) = actor[field].as_object_mut() {
                        values.remove("network_rx_bytes");
                        values.remove("network_tx_bytes");
                    }
                }
                actor["network_unavailable_samples"] = (*count).into();
            }
        }
        report["capture_epoch_boundaries_observed"] = checked.boundaries.into();
        report["capture_collector_gap_actor_samples"] = checked.gaps.into();
        report["native_observation_scope"] = "Capture counts describe the entire sealed stream; metric fold follows the selected phase prefix. Actors are separate Docker ID/StartedAt epochs, excluding restart edges. Missing selected network samples omit that epoch's network totals/deltas. Other within-epoch reset arithmetic remains legacy; aggregate memory sums available actors per poll and is not a complete fleet estimate during gaps.".into();
        if receipt(root, &proof_path)? != proof_bytes {
            return Err(invalid("Observer receipt changed during reduction"));
        }
        Ok(report)
    })
}

pub fn summarize(root: &Path, path: &Path, prefix: Option<&str>) -> io::Result<Value> {
    frozen_file(root, path, |input| {
        let first: Value = serde_json::from_slice(&header(input)?).map_err(io::Error::other)?;
        if first.get("observer").is_some() {
            return native(root, path, prefix);
        }
        if first["command"].as_array().is_some_and(|args| {
            args.iter().any(|v| v == "--file")
                && args
                    .iter()
                    .any(|v| v == "COMPOSE_PROJECT_NAME=obs-three-signal-incident")
        }) {
            return Err(invalid("Native command lacks its observer source header"));
        }
        if let Some(run) = first["run_id"].as_u64() {
            let source = if path.is_absolute() {
                path.to_path_buf()
            } else {
                root.join(path)
            };
            match fs::symlink_metadata(
                source.with_file_name(format!("resource-observation-{run}.json")),
            ) {
                Ok(_) => return Err(invalid("Native receipt lacks its observer source header")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        input.rewind()?;
        docker_resource_reducer::reduce(path, BufReader::new(input), prefix)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    struct Capture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        path: PathBuf,
        rows: Vec<Value>,
    }
    impl Capture {
        fn new(target: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            fs::create_dir(root.join("results")).unwrap();
            let path = root.join("results/resources-1.jsonl");
            let command = vec![
                "make".into(),
                "--directory".into(),
                root.to_string_lossy().into_owned(),
                "--file".into(),
                root.join("Makefile").to_string_lossy().into_owned(),
                target.into(),
                format!("COMPOSE_PROJECT_NAME={PROJECT}"),
            ];
            let rows = vec![
                json!({"type":"environment","run_id":1,"command":command,"observer":{"source_sha256":"a".repeat(64),"binary_sha256":"b".repeat(64),"docker_endpoint":"unix:///owned/docker.sock","project":PROJECT,"root":root,"epoch_keys":true}}),
            ];
            Self {
                _tmp: tmp,
                root,
                path,
                rows,
            }
        }
        fn sample(&mut self, epoch: &str, cpu: u64, network: Value) {
            let id = "c".repeat(64);
            self.rows.push(json!({"type":"resources","phase":"write","actors":[{"id":json!([id,epoch]).to_string(),"names":["/writer"],"configuration":{"container_id":id,"started_at":epoch},"counters":{"read":format!("2026-11-30T01:00:{:02}Z", self.rows.len()),"cpu_stats":{"cpu_usage":{"total_usage":cpu}},"memory_stats":{"usage":17},"networks":network}}]}));
        }
        fn save(&self) {
            let raw = self
                .rows
                .iter()
                .map(|v| format!("{v}\n"))
                .collect::<String>();
            fs::write(&self.path, &raw).unwrap();
            let receipt = json!({"run_id":1,"observer":self.rows[0]["observer"],"stream_sha256":format!("{:x}",Sha256::digest(raw)),"complete":true,"controller_exit_code":0,"interrupted_by":null,"collector_error":null});
            fs::write(self.proof(), receipt.to_string()).unwrap();
        }
        fn proof(&self) -> PathBuf {
            self.path.with_file_name("resource-observation-1.json")
        }
        fn report(&self) -> io::Result<Value> {
            summarize(&self.root, &self.path, None)
        }
    }
    #[test]
    fn complete_seals_bind_stream_owner_and_terminal_status() {
        let mut c = Capture::new("test-case");
        c.sample("2026-11-30T01:00:00Z", 10, json!({}));
        c.save();
        assert!(c.report().is_ok());
        for (field, value) in [
            ("complete", json!(false)),
            ("controller_exit_code", json!(42)),
            ("collector_error", json!("failure")),
            ("stream_sha256", json!("d".repeat(64))),
        ] {
            c.save();
            let mut proof: Value = serde_json::from_slice(&fs::read(c.proof()).unwrap()).unwrap();
            proof[field] = value;
            fs::write(c.proof(), proof.to_string()).unwrap();
            assert!(c.report().is_err(), "{field}");
        }
        c.save();
        fs::remove_file(c.proof()).unwrap();
        assert!(c.report().is_err());
        c.rows[0]["observer"]["project"] = json!("foreign");
        c.save();
        assert!(c.report().is_err());
        c.rows[0]["observer"]["project"] = json!(PROJECT);
        c.rows[0]["observer"]["root"] = json!("/foreign");
        c.save();
        assert!(c.report().is_err());
    }
    #[test]
    fn epochs_exclude_larger_restart_counters_and_preserve_gap_scope() {
        let mut c = Capture::new("test-case");
        c.sample("2026-11-30T01:00:00.000000001Z", 10, json!({}));
        c.sample("2026-11-30T01:00:00.000000001Z", 20, json!({}));
        c.sample("2026-11-30T01:00:00.000000002Z", 100, json!({}));
        c.sample("2026-11-30T01:00:00.000000002Z", 130, Value::Null);
        c.rows.push(json!({"type":"resources","phase":"setup","actors":[{"id":"d".repeat(64),"collector_error":"disappeared"}]}));
        c.save();
        let out = c.report().unwrap();
        assert_eq!(out["actors"].as_array().unwrap().len(), 2);
        assert_eq!(out["capture_epoch_boundaries_observed"], 1);
        assert_eq!(out["capture_collector_gap_actor_samples"], 1);
        assert!(
            (out["actors"][0]["counter_deltas"]["cpu_core_s"]
                .as_f64()
                .unwrap()
                - 1e-8)
                .abs()
                < 1e-20
        );
        assert!(
            (out["actors"][1]["counter_deltas"]["cpu_core_s"]
                .as_f64()
                .unwrap()
                - 3e-8)
                .abs()
                < 1e-20
        );
        assert!(
            out["actors"][1]["counter_deltas"]
                .get("network_rx_bytes")
                .is_none()
        );
        assert_eq!(out["actors"][1]["network_unavailable_samples"], 1);
        assert!(summarize(&c.root, &c.path, Some("absent")).is_err());
        assert!(summarize(&c.root, &c.path, Some("")).is_ok());
        c.rows.swap(1, 3);
        c.save();
        assert!(c.report().is_err());
    }
    #[test]
    fn zero_samples_are_only_valid_for_setup_or_teardown() {
        let c = Capture::new("infrastructure");
        c.save();
        assert!(c.report().is_ok());
        let c = Capture::new("remove");
        c.save();
        assert!(c.report().is_ok());
        let c = Capture::new("test-case");
        c.save();
        assert!(c.report().is_err());
    }
    #[test]
    fn receipt_or_journal_links_and_partial_native_headers_refuse() {
        let mut c = Capture::new("infrastructure");
        c.save();
        let external = c.root.join("outside");
        fs::write(&external, fs::read(c.proof()).unwrap()).unwrap();
        fs::remove_file(c.proof()).unwrap();
        symlink(&external, c.proof()).unwrap();
        assert!(c.report().is_err());
        fs::remove_file(c.proof()).unwrap();
        c.save();
        c.rows[0].as_object_mut().unwrap().remove("observer");
        c.save();
        assert!(c.report().is_err());
        fs::remove_file(c.proof()).unwrap();
        assert!(c.report().is_err());
        c.rows[0]["command"] = json!(["make", "--directory", c.root, "infrastructure"]);
        c.save();
        fs::remove_file(c.proof()).unwrap();
        assert!(c.report().is_ok());
    }
    #[test]
    fn truncated_or_duplicate_typed_fields_refuse() {
        let c = Capture::new("infrastructure");
        c.save();
        let raw = fs::read_to_string(&c.path).unwrap();
        fs::write(&c.path, raw.trim_end()).unwrap();
        assert!(c.report().is_err());
        c.save();
        let proof = fs::read_to_string(c.proof()).unwrap();
        fs::write(
            c.proof(),
            proof.replacen(
                "\"complete\":true",
                "\"complete\":true,\"complete\":false",
                1,
            ),
        )
        .unwrap();
        assert!(c.report().is_err());
    }
}
