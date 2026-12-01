//! Pure validation of captured Kubernetes evidence. Jobs, publication and fencing policy stay in Python.
use crate::{SIGNALS, invalid};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

const LIMIT: u64 = 32 * 1024 * 1024;
const STORAGE_SCOPE: &str =
    "Read-only native PVC allocation; emptyDir/cache only where kubelet reports them";
const PARTS_SCOPE: &str = "Active native MergeTree parts in selected example tables across all runs/self telemetry; excludes queues, metadata databases, WAL and temporary files. Not a whole-platform or source-input compression ratio.";

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    PrivateContext {
        configuration: Value,
        context: String,
        ports: Option<Vec<Value>>,
    },
    VerifiedTeardown {
        receipt: Value,
        context: String,
        container_id: String,
        witnesses: Value,
    },
    ReuseBuild {
        receipt: Value,
        image: String,
        image_id: Option<String>,
        input_hash: String,
    },
    Backend {
        pods: Vec<Value>,
        cluster: String,
        container: String,
    },
    JobState {
        original: Value,
        current: Value,
    },
    RecoveryReady {
        before: Value,
        after: Value,
        cluster: String,
        container: String,
    },
    Publication {
        case: PathBuf,
        kind: String,
    },
    LiveReady {
        case: PathBuf,
    },
    OriginalVerdict {
        case: PathBuf,
    },
    Fence {
        case: PathBuf,
    },
    Cases {
        generation: String,
    },
    Case {
        case: PathBuf,
        system: String,
        generation: String,
    },
    Source {
        manifest: PathBuf,
    },
    Claims {
        pvc: Value,
    },
    Binding {
        claim: Claim,
        pv: Value,
    },
    Storage {
        claims: BTreeMap<String, Claim>,
        logs: BTreeMap<String, PathBuf>,
        native: Option<String>,
        summary: Value,
        namespace: String,
    },
}
#[derive(Deserialize, serde::Serialize)]
pub struct Claim {
    uid: String,
    volume: Option<String>,
    phase: Option<String>,
}

#[derive(Deserialize)]
struct OriginalStatus {
    common_projection_passed: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("Missing/non-string {key}")))
}
fn array<'a>(value: &'a Value, key: &str) -> io::Result<&'a Vec<Value>> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(format!("Expected {key} array")))
}
fn unlinked(path: &Path) -> io::Result<()> {
    for parent in path.ancestors() {
        if fs::symlink_metadata(parent)?.is_symlink() {
            return Err(invalid(format!(
                "Linked evidence path: {}",
                parent.display()
            )));
        }
    }
    Ok(())
}
fn owned(root: &Path, path: &Path) -> io::Result<()> {
    let relative = path
        .strip_prefix(root.join("results/cases"))
        .map_err(|_| invalid("Evidence escaped this platform's cases"))?;
    if relative
        .components()
        .any(|v| !matches!(v, Component::Normal(_)))
    {
        return Err(invalid("Non-normal evidence path"));
    }
    let first = relative
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .ok_or_else(|| invalid("Missing case ID"))?;
    if first.len() != 32
        || !first
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(invalid("Invalid case ID"));
    }
    unlinked(path)
}
fn case_id<'a>(root: &Path, path: &'a Path) -> io::Result<&'a str> {
    owned(root, path)?;
    if path.parent() != Some(root.join("results/cases").as_path()) {
        return Err(invalid("Expected a direct case directory"));
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Missing case ID"))
}
fn stamp(meta: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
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
fn file<T>(path: &Path, read: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    unlinked(path)?;
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() {
        return Err(invalid("Expected regular evidence file"));
    }
    let mut stream = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if stamp(&before) != stamp(&stream.metadata()?) {
        return Err(invalid("Evidence changed before read"));
    }
    let result = read(&mut stream)?;
    if stamp(&before) != stamp(&stream.metadata()?)
        || stamp(&before) != stamp(&fs::symlink_metadata(path)?)
    {
        return Err(invalid("Evidence changed during read"));
    }
    Ok(result)
}
fn bytes(path: &Path) -> io::Result<Vec<u8>> {
    file(path, |f| {
        let mut result = Vec::new();
        f.take(LIMIT + 1).read_to_end(&mut result)?;
        if result.len() as u64 > LIMIT {
            return Err(invalid("Oversized evidence"));
        }
        Ok(result)
    })
}
fn hash(path: &Path) -> io::Result<String> {
    file(path, |f| {
        let mut hash = Sha256::new();
        let mut buffer = [0_u8; 65536];
        loop {
            let n = f.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Ok(format!("{:x}", hash.finalize()))
    })
}
fn source_hash(path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_symlink() {
        return hash(path);
    }
    let relative = match path.file_name().and_then(|name| name.to_str()) {
        Some("admission-history.go") => "../../three-signal-incident/incident-workload/history.go",
        Some("corpus.go") => "../../three-signal-incident/incident-workload/corpus.go",
        Some("logs_reader.go") => "../../three-signal-incident/incident-workload/logs_reader.go",
        Some("metrics_reader.go") => {
            "../../three-signal-incident/incident-workload/metrics_reader.go"
        }
        Some("traces_reader.go") => {
            "../../three-signal-incident/incident-workload/traces_reader.go"
        }
        Some("storage-observer.go") => "../../greptime-victoria/telemetry-workload/disk.go",
        _ => return Err(invalid("Unexpected linked workload source")),
    };
    if fs::read_link(path)? != Path::new(relative) {
        return Err(invalid("Unexpected workload source link target"));
    }
    let before = fs::symlink_metadata(path)?;
    let result = hash(&path.parent().unwrap().join(relative))?;
    if stamp(&before) != stamp(&fs::symlink_metadata(path)?)
        || fs::read_link(path)? != Path::new(relative)
    {
        return Err(invalid("Workload source link changed during read"));
    }
    Ok(result)
}
fn parsed(path: &Path) -> io::Result<Value> {
    serde_json::from_slice(&bytes(path)?).map_err(io::Error::other)
}
fn bound(claim: &Claim) -> io::Result<()> {
    if claim.uid.is_empty()
        || claim.phase.as_deref() != Some("Bound")
        || claim.volume.as_ref().is_none_or(String::is_empty)
    {
        return Err(invalid("Expected bound example-owned persistent storage"));
    }
    Ok(())
}
fn binding(claim: &Claim, pv: &Value) -> io::Result<()> {
    bound(claim)?;
    if text(&pv["spec"]["claimRef"], "uid")? != claim.uid {
        return Err(invalid("Persistent-volume claim binding differs"));
    }
    Ok(())
}
fn claims(pvc: &Value) -> io::Result<Value> {
    let mut claims = Map::new();
    for claim in array(pvc, "items")? {
        let name = text(&claim["metadata"], "name")?;
        let identity = json!({
            "uid":text(&claim["metadata"],"uid")?,
            "volume":claim["spec"].get("volumeName").cloned().unwrap_or(Value::Null),
            "phase":claim["status"].get("phase").cloned().unwrap_or(Value::Null),
        });
        if claims.insert(name.into(), identity).is_some() {
            return Err(invalid("Duplicate PVC name"));
        }
    }
    Ok(Value::Object(claims))
}
pub fn evaluate(root: &Path, request: Request) -> io::Result<Value> {
    match request {
        Request::PrivateContext {
            configuration,
            context,
            ports,
        } => {
            crate::kind_identity::private_context(root, &configuration, &context, ports.as_deref())
        }
        Request::VerifiedTeardown {
            receipt,
            context,
            container_id,
            witnesses,
        } => crate::kind_identity::teardown(root, &receipt, &context, &container_id, &witnesses),
        Request::ReuseBuild {
            receipt,
            image,
            image_id,
            input_hash,
        } => Ok(crate::kind_identity::reuse_build(
            &receipt,
            &image,
            image_id.as_deref(),
            &input_hash,
        )),
        Request::Backend {
            pods,
            cluster,
            container,
        } => crate::phases::backend(pods, &cluster, &container),
        Request::JobState { original, current } => crate::phases::job(original, current),
        Request::RecoveryReady {
            before,
            after,
            cluster,
            container,
        } => crate::phases::recovery(before, after, &cluster, &container),
        Request::Publication { case, kind } => {
            let run = case_id(root, &case)?;
            let fixture = serde_json::from_slice(&bytes(&case.join("fixture.json"))?)
                .map_err(io::Error::other)?;
            let raw = bytes(&case.join("publisher.log"))?;
            crate::phases::publication(
                std::str::from_utf8(&raw).map_err(io::Error::other)?,
                &kind,
                fixture,
                run,
            )
        }
        Request::OriginalVerdict { case } => {
            case_id(root, &case)?;
            let status: OriginalStatus = serde_json::from_slice(&bytes(&case.join("status.json"))?)
                .map_err(|error| invalid(format!("Failed/incomplete original case: {error}")))?;
            if !status.common_projection_passed {
                return Err(invalid(
                    "Failed/incomplete original case blocks qualification or deletion",
                ));
            }
            Ok(Value::Null)
        }
        Request::LiveReady { case } => {
            let run = case_id(root, &case)?;
            let path = case.join("data/reader/reads.jsonl");
            let before = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!(false)),
                result => result?,
            };
            unlinked(&path)?;
            if !before.is_file() || before.len() > LIMIT {
                return Err(invalid("Invalid/oversized live reader journal"));
            }
            let mut stream = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            let opened = stream.metadata()?;
            if opened.dev() != before.dev() || opened.ino() != before.ino() {
                return Err(invalid("Live journal replaced before read"));
            }
            // A live reader appends. Inspect only the captured prefix; a final partial
            // row cannot establish readiness. Replacement/truncation never qualifies.
            let mut raw = Vec::new();
            (&mut stream).take(before.len()).read_to_end(&mut raw)?;
            let after = fs::symlink_metadata(&path)?;
            if raw.len() as u64 != before.len()
                || after.dev() != before.dev()
                || after.ino() != before.ino()
                || after.len() < before.len()
            {
                return Err(invalid("Live journal replaced/truncated during read"));
            }
            crate::phases::live_ready(&raw, run)
        }

        Request::Fence { case } => {
            owned(root, &case)?;
            let mut histories = Map::new();
            for signal in SIGNALS {
                histories.insert(
                    signal.into(),
                    json!(hash(&case.join(format!("data/{signal}/requests.jsonl")))?),
                );
            }
            let target = case.join("data/fenced.json");
            match fs::symlink_metadata(&target) {
                Ok(_) => {
                    let existing = parsed(&target)?;
                    if existing["actors_stopped"] != Value::Bool(true)
                        || existing["histories"] != json!(histories)
                    {
                        return Err(invalid(
                            "Frozen source histories changed or actors not stopped",
                        ));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            Ok(json!({"actors_stopped":true,"histories":histories}))
        }
        Request::Cases { generation } => {
            let cases = root.join("results/cases");
            if !crate::optional_directory(&cases)? {
                return Ok(json!([]));
            }
            unlinked(&cases)?;
            let mut paths = Vec::new();
            for entry in fs::read_dir(&cases)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    return Err(invalid("Linked case directory"));
                }
                if !kind.is_dir() {
                    continue;
                }
                let path = entry.path().join("case.json");
                match fs::symlink_metadata(&path) {
                    Ok(_) => {
                        owned(root, &path)?;
                        let value = parsed(&path)?;
                        if text(&value, "cluster_generation")? == generation {
                            paths.push(path.parent().unwrap().to_path_buf());
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            paths.sort();
            Ok(json!(paths))
        }
        Request::Case {
            case,
            system,
            generation,
        } => {
            owned(root, &case)?;
            let value = parsed(&case.join("case.json"))?;
            if text(&value, "system")? != system
                || text(&value, "cluster_generation")? != generation
            {
                return Err(invalid(
                    "Case belongs to a different backend or cluster generation",
                ));
            }
            Ok(value)
        }
        Request::Source { manifest } => {
            owned(root, &manifest)?;
            let mut actual = BTreeMap::new();
            let raw = String::from_utf8(bytes(&manifest)?).map_err(io::Error::other)?;
            for line in raw.lines() {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields.len() == 2
                    && fields[0].len() == 64
                    && fields[0]
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    && actual
                        .insert(fields[1].to_owned(), fields[0].to_owned())
                        .is_some()
                {
                    return Err(invalid("Duplicate source manifest entry"));
                }
            }
            let source = root.join("incident-workload");
            if fs::read_link(&source)? != Path::new("../../incident-workload") {
                return Err(invalid("Unexpected tracked workload source link"));
            }
            let source = root
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| invalid("Missing source owner"))?
                .join("incident-workload");
            unlinked(&source)?;
            let mut expected = BTreeMap::new();
            for entry in fs::read_dir(&source)? {
                let path = entry?.path();
                if path.extension().is_some_and(|e| e == "go")
                    || path
                        .file_name()
                        .is_some_and(|n| n == "go.mod" || n == "go.sum")
                {
                    expected.insert(
                        path.file_name()
                            .unwrap()
                            .to_str()
                            .ok_or_else(|| invalid("Non-UTF8 source name"))?
                            .to_owned(),
                        source_hash(&path)?,
                    );
                }
            }
            if !expected.contains_key("go.mod")
                || !expected.contains_key("go.sum")
                || expected.len() <= 2
                || actual != expected
            {
                return Err(invalid(
                    "Loaded Kubernetes workload image differs from current source",
                ));
            }
            Ok(json!(expected))
        }
        Request::Claims { pvc } => claims(&pvc),
        Request::Binding { claim, pv } => {
            binding(&claim, &pv)?;
            Ok(Value::Null)
        }
        Request::Storage {
            claims,
            logs,
            native,
            summary,
            namespace,
        } => {
            if claims.is_empty() || claims.keys().ne(logs.keys()) {
                return Err(invalid("Expected one volume log per bound claim"));
            }
            let mut volumes = Map::new();
            for (name, claim) in &claims {
                // Binding was checked before launching each measurement Job.
                bound(claim)?;
                let path = &logs[name];
                owned(root, path)?;
                let raw = String::from_utf8(bytes(path)?).map_err(io::Error::other)?;
                let mut snapshots = Vec::new();
                for line in raw.lines().filter(|l| l.starts_with('{')) {
                    let row: Value = serde_json::from_str(line).map_err(io::Error::other)?;
                    if row.get("event").and_then(Value::as_str) == Some("data-volume-snapshot") {
                        snapshots.push(row);
                    }
                }
                if snapshots.len() != 1 {
                    return Err(invalid("Missing/duplicate native volume measurement"));
                }
                volumes.insert(name.clone(), snapshots.remove(0));
            }
            let mut result = json!({"claims":claims,"volumes":volumes,"scope":STORAGE_SCOPE});
            if let Some(raw) = native {
                let mut tables = Vec::new();
                for line in raw.lines().filter(|l| !l.trim().is_empty()) {
                    let mut row: Value = serde_json::from_str(line).map_err(io::Error::other)?;
                    let uncompressed = row
                        .get("uncompressed_bytes")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| invalid("Invalid uncompressed bytes"))?;
                    let compressed = row
                        .get("compressed_bytes")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| invalid("Invalid compressed bytes"))?;
                    row["uncompressed_to_compressed_ratio"] = if compressed == 0 {
                        Value::Null
                    } else {
                        json!(uncompressed as f64 / compressed as f64)
                    };
                    tables.push(row);
                }
                result["native_merge_tree_parts"] = json!({"tables":tables,"scope":PARTS_SCOPE});
            }
            if !summary.is_object() {
                return Err(invalid("Expected kubelet summary object"));
            }
            let mut pods = Vec::new();
            if let Some(value) = summary.get("pods") {
                for pod in value
                    .as_array()
                    .ok_or_else(|| invalid("Expected summary pods array"))?
                {
                    if text(&pod["podRef"], "namespace")? == namespace {
                        pods.push(json!({"pod":text(&pod["podRef"],"name")?,"pod_uid":text(&pod["podRef"],"uid")?,"volume":pod.get("volume").cloned().unwrap_or_else(||json!([]))}));
                    }
                }
            }
            result["kubelet_volumes"] = json!(pods);
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn evaluate_json(root: &Path, request: Value) -> io::Result<Value> {
        evaluate(
            root,
            serde_json::from_value(request).map_err(io::Error::other)?,
        )
    }
    fn case(root: &Path) -> PathBuf {
        let case = root.join("results/cases/0123456789abcdef0123456789abcdef");
        fs::create_dir_all(&case).unwrap();
        case
    }
    fn claim() -> Value {
        json!({"uid":"uid", "volume":"pv", "phase":"Bound"})
    }

    #[test]
    fn cases_select_only_the_requested_generation_and_keep_original_metadata() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let case = case(&root);
        let original =
            json!({"system":"owned","cluster_generation":"old","kind":"failover","passed":false});
        fs::write(case.join("case.json"), original.to_string())?;
        assert_eq!(
            evaluate_json(&root, json!({"mode":"cases","generation":"new"}))?,
            json!([])
        );
        assert_eq!(
            evaluate_json(&root, json!({"mode":"cases","generation":"old"}))?,
            json!([case])
        );
        let request = json!({"mode":"case","case":case,"generation":"old","system":"owned"});
        assert_eq!(evaluate_json(&root, request.clone())?, original);
        let mut different = request;
        different["system"] = json!("foreign");
        assert!(evaluate_json(&root, different).is_err());
        Ok(())
    }

    #[test]
    fn histories_bind_all_three_original_byte_streams() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let case = case(&root);
        for signal in SIGNALS {
            let path = case.join(format!("data/{signal}"));
            fs::create_dir_all(&path)?;
            fs::write(path.join("requests.jsonl"), b"original\n")?;
        }
        let request = json!({"mode":"fence","case":case});
        let original = evaluate_json(&root, request.clone())?;
        fs::write(case.join("data/fenced.json"), original.to_string())?;
        assert_eq!(evaluate_json(&root, request.clone())?, original);
        for stopped in [json!(false), json!("true"), Value::Null] {
            let mut false_fence = original.clone();
            false_fence["actors_stopped"] = stopped;
            fs::write(case.join("data/fenced.json"), false_fence.to_string())?;
            assert!(evaluate_json(&root, request.clone()).is_err());
        }
        fs::remove_file(case.join("data/fenced.json"))?;
        symlink(
            case.join("data/missing.json"),
            case.join("data/fenced.json"),
        )?;
        assert!(evaluate_json(&root, request.clone()).is_err());
        fs::remove_file(case.join("data/fenced.json"))?;
        fs::write(case.join("data/fenced.json"), original.to_string())?;
        fs::write(case.join("data/logs/requests.jsonl"), b"changed\n")?;
        assert!(evaluate_json(&root, request.clone()).is_err());
        fs::remove_file(case.join("data/logs/requests.jsonl"))?;
        symlink(
            case.join("data/metrics/requests.jsonl"),
            case.join("data/logs/requests.jsonl"),
        )?;
        assert!(evaluate_json(&root, request).is_err());
        Ok(())
    }

    #[test]
    fn claims_and_binding_do_not_accept_missing_or_different_identity() -> io::Result<()> {
        let root = Path::new("/");
        let pvc = json!({"items":[{"metadata":{"name":"data","uid":"uid"},"spec":{"volumeName":"pv"},"status":{"phase":"Bound"}}]});
        assert_eq!(
            evaluate_json(root, json!({"mode":"claims","pvc":pvc}))?,
            json!({"data":claim()})
        );
        assert!(evaluate_json(root, json!({"mode":"claims","pvc":{"items":{}}})).is_err());
        assert!(
            evaluate_json(
                root,
                json!({"mode":"claims","pvc":{"items":[{"metadata":{"name":"data","uid":null}}]}})
            )
            .is_err()
        );
        for phase in [json!(null), json!("Pending")] {
            let mut c = claim();
            c["phase"] = phase;
            assert!(
                evaluate_json(
                    root,
                    json!({"mode":"binding","claim":c,"pv":{"spec":{"claimRef":{"uid":"uid"}}}})
                )
                .is_err()
            );
        }
        assert!(evaluate_json(root,json!({"mode":"binding","claim":claim(),"pv":{"spec":{"claimRef":{"uid":"replacement"}}}})).is_err());
        Ok(())
    }

    #[test]
    fn storage_keeps_original_measurement_and_zero_ratio_without_foreign_pods() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let case = case(&root);
        let log = case.join("volume.log");
        let snapshot = json!({"event":"data-volume-snapshot","allocated_bytes":123,"disappeared_during_scan":2});
        fs::write(&log, format!("prefix log\n{snapshot}\n"))?;
        let request = json!({"mode":"storage","claims":{"data":claim()},"logs":{"data":log},"namespace":"owned","native":"{\"uncompressed_bytes\":50,\"compressed_bytes\":0}\n", "summary":{"pods":[{"podRef":{"namespace":"other"}}, {"podRef":{"namespace":"owned","name":"pod","uid":"original"}}]}});
        let result = evaluate_json(&root, request.clone())?;
        assert_eq!(result["volumes"]["data"], snapshot);
        assert_eq!(
            result["native_merge_tree_parts"]["tables"][0]["uncompressed_to_compressed_ratio"],
            Value::Null
        );
        assert_eq!(
            result["kubelet_volumes"],
            json!([{"pod":"pod","pod_uid":"original","volume":[]}])
        );
        fs::write(&log, format!("{snapshot}\n{snapshot}\n"))?;
        assert!(evaluate_json(&root, request.clone()).is_err());
        fs::write(&log, b"{not json}\n")?;
        assert!(evaluate_json(&root, request.clone()).is_err());
        fs::write(&log, format!("{snapshot}\n"))?;
        let mut missing = request;
        missing["logs"] = json!({});
        assert!(evaluate_json(&root, missing).is_err());
        Ok(())
    }

    #[test]
    fn source_requires_exact_manifest_without_duplicate_or_changed_entries() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let root = base.join("kubernetes/platform");
        fs::create_dir_all(&root)?;
        let case = case(&root);
        let source = base.join("incident-workload");
        fs::create_dir_all(&source)?;
        symlink("../../incident-workload", root.join("incident-workload"))?;
        for name in ["go.mod", "go.sum", "main.go"] {
            fs::write(source.join(name), name)?;
        }
        let manifest = case.join("manifest.log");
        let mut raw = String::new();
        for name in ["go.mod", "go.sum", "main.go"] {
            raw += &format!("{} {name}\n", hash(&source.join(name))?);
        }
        fs::write(&manifest, &raw)?;
        let request = json!({"mode":"source","manifest":manifest});
        assert_eq!(
            evaluate_json(&root, request.clone())?
                .as_object()
                .unwrap()
                .len(),
            3
        );
        fs::write(&manifest, format!("{raw}{raw}"))?;
        assert!(evaluate_json(&root, request.clone()).is_err());
        fs::write(&manifest, raw)?;
        fs::write(source.join("main.go"), "changed")?;
        assert!(evaluate_json(&root, request).is_err());
        Ok(())
    }
}
