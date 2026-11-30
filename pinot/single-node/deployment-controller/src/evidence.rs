use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;

/// Example paths are absolute under the canonical checkout. Refuse linked or
/// non-directory ancestors before reads, publication, or cleanup can escape it.
pub fn real_tree(path: &Path, allow_missing: bool) -> Result<()> {
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("symlink in owned path: {}", current.display()).into());
            }
            Ok(metadata) if !metadata.is_dir() && current != path => {
                return Err("owned path ancestor is not a directory".into());
            }
            Ok(_) => {}
            Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub const ROLES: [&str; 4] = ["zookeeper", "controller", "broker", "server"];
pub const SERVICES: [&str; 5] = ["zookeeper", "controller", "broker", "server", "admin"];

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Resources {
    pub containers: BTreeMap<String, String>,
    pub volumes: BTreeMap<String, String>,
    pub networks: BTreeMap<String, String>,
}

impl Resources {
    pub fn validate_complete(&self) -> Result<()> {
        if self.containers.len() != SERVICES.len()
            || SERVICES.iter().any(|r| !self.containers.contains_key(*r))
        {
            return Err(
                "owned receipt must identify four native roles and the stopped admin service"
                    .into(),
            );
        }
        for id in self.containers.values().chain(self.networks.values()) {
            if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("invalid or empty Docker identity in owner receipt".into());
            }
        }
        if self.volumes.values().any(String::is_empty) {
            return Err("missing volume creation identity".into());
        }
        if self.volumes.len() != 5 || self.networks.len() != 1 {
            return Err("owned receipt must identify all five volumes and the lab network".into());
        }
        Ok(())
    }

    pub fn accepts_remaining(&self, actual: &Self) -> bool {
        fn subset(expected: &BTreeMap<String, String>, actual: &BTreeMap<String, String>) -> bool {
            actual
                .iter()
                .all(|(name, identity)| expected.get(name) == Some(identity))
        }
        subset(&self.containers, &actual.containers)
            && subset(&self.volumes, &actual.volumes)
            && subset(&self.networks, &actual.networks)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Teardown {
    pub source_sha256: String,
    pub resources: Resources,
    pub archive: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SetupIntent {
    pub sources: BTreeMap<String, String>,
    pub ownership_sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SetupAction {
    CreateTable,
    Ingest,
    Reconcile,
    Verify,
}

pub fn setup_action(
    table: bool,
    owned_setup: bool,
    started: bool,
    complete: bool,
) -> Result<SetupAction> {
    if (started || complete) && !owned_setup || complete && !started {
        return Err("setup receipts are inconsistent".into());
    }
    if !table {
        return if started {
            Err("ingestion table disappeared; preserve its evidence".into())
        } else {
            Ok(SetupAction::CreateTable)
        };
    }
    if !owned_setup {
        return Err("table exists without owned setup intent; refusing to reload it".into());
    }
    Ok(if complete {
        SetupAction::Verify
    } else if started {
        SetupAction::Reconcile
    } else {
        SetupAction::Ingest
    })
}

#[derive(Deserialize, Serialize)]
pub struct ArchiveOwner {
    pub intent: Teardown,
    pub files: BTreeMap<String, String>,
}

pub fn reserve_archive(archive: &Path, intent: &Teardown, active: &Path) -> Result<ArchiveOwner> {
    real_tree(archive, true)?;
    real_tree(active, false)?;
    let owner = archive.join("archive-owner.json");
    if !archive.exists() {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(active)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "non-UTF8 evidence name")?;
            if archive_evidence(&name) {
                if !entry.file_type()?.is_file() {
                    return Err("source evidence is not a regular file".into());
                }
                files.insert(name, digest(&entry.path())?);
            }
        }
        for required in [
            "owner",
            "verified-down",
            "verified.json",
            "teardown-intent.json",
        ] {
            if !files.contains_key(required) {
                return Err(format!("missing archive source {required}").into());
            }
        }
        let receipt = ArchiveOwner {
            intent: intent.clone(),
            files,
        };
        fs::create_dir(archive)?; // Never adopt an unrelated existing directory.
        seal(&owner, &receipt)?;
        File::open(archive.parent().ok_or("archive has no parent")?)?.sync_all()?;
    }
    if !fs::symlink_metadata(archive)?.is_dir() || !fs::symlink_metadata(&owner)?.is_file() {
        return Err("archive ownership path is not a regular owned directory/file".into());
    }
    let receipt: ArchiveOwner = read(&owner)?;
    if receipt.intent != *intent {
        return Err("archive ownership differs from teardown intent".into());
    }
    for entry in fs::read_dir(archive)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF8 archive name")?;
        if name != "archive-owner.json" && !receipt.files.contains_key(&name) {
            return Err(format!("unrecognized archive content {name}").into());
        }
        if !entry.file_type()?.is_file() {
            return Err("archive contains a non-regular file".into());
        }
        if let Some(expected) = receipt.files.get(&name)
            && digest(&entry.path())? != *expected
        {
            return Err("archived evidence changed after reservation".into());
        }
    }
    // Every remaining active evidence file must be captured in the reservation.
    for entry in fs::read_dir(active)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF8 source name")?;
        if archive_evidence(&name) && receipt.files.get(&name) != Some(&digest(&entry.path())?) {
            return Err("source evidence changed after archive reservation".into());
        }
    }
    // Validate the complete reservation, including files absent from BOTH
    // directory enumerations, before any native resource can be deleted.
    for (name, expected) in &receipt.files {
        use std::os::unix::fs::MetadataExt;
        if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name.as_str())
            || !archive_evidence(name)
        {
            return Err("invalid reserved evidence filename".into());
        }
        let source = active.join(name);
        let destination = archive.join(name);
        let retained = match (
            fs::symlink_metadata(&source),
            fs::symlink_metadata(&destination),
        ) {
            (Ok(a), Ok(b))
                if a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino() =>
            {
                &source
            }
            (Ok(a), Err(error)) if a.is_file() && error.kind() == std::io::ErrorKind::NotFound => {
                &source
            }
            (Err(error), Ok(b)) if b.is_file() && error.kind() == std::io::ErrorKind::NotFound => {
                &destination
            }
            _ => {
                return Err(
                    format!("reserved evidence missing, ambiguous or invalid: {name}").into(),
                );
            }
        };
        if digest(retained)? != *expected {
            return Err(format!("reserved evidence changed: {name}").into());
        }
    }
    Ok(receipt)
}

fn archive_evidence(name: &str) -> bool {
    matches!(
        name,
        "owner"
            | "verified-down"
            | "verified.json"
            | "teardown-intent.json"
            | "setup-intent.json"
            | "ingestion-started.json"
            | "ingestion-complete.json"
    ) || name.starts_with("verified-") && name.ends_with(".json")
}

pub fn record_verification(results: &Path, response: &Value) -> Result<()> {
    real_tree(results, false)?;
    real_tree(&results.join("verified.json"), true)?;
    let capture = results.join(format!(
        "verified-{}.json",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    seal(&capture, response)?;
    fs::write(
        results.join("verified.json"),
        serde_json::to_vec_pretty(response)?,
    )?;
    Ok(())
}

pub fn archive_file(source: &Path, destination: &Path, expected: &str) -> Result<()> {
    real_tree(source, true)?;
    real_tree(destination, true)?;
    use std::os::unix::fs::MetadataExt;
    let source_meta = fs::symlink_metadata(source);
    let destination_meta = fs::symlink_metadata(destination);
    match (source_meta, destination_meta) {
        (Ok(a), Ok(b)) => {
            if !a.is_file() || !b.is_file() || a.dev() != b.dev() || a.ino() != b.ino() {
                return Err("archive destination collision; refusing to overwrite".into());
            }
        }
        (Ok(a), Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            if !a.is_file() || digest(source)? != expected {
                return Err("source evidence changed before archival".into());
            }
            fs::hard_link(source, destination)?; // Atomic no-clobber publication.
        }
        (Err(error), Ok(b)) if error.kind() == std::io::ErrorKind::NotFound => {
            if !b.is_file() || digest(destination)? != expected {
                return Err("archived evidence differs from reservation".into());
            }
            return Ok(());
        }
        _ => return Err("missing or unreadable source/archive evidence".into()),
    }
    if digest(destination)? != expected {
        return Err("archive evidence differs from reservation".into());
    }
    File::open(destination.parent().ok_or("archive has no parent")?)?.sync_all()?;
    fs::remove_file(source)?;
    File::open(source.parent().ok_or("source has no parent")?)?.sync_all()?;
    Ok(())
}

pub fn digest(path: &Path) -> Result<String> {
    real_tree(path, false)?;
    Ok(digest_bytes(&fs::read(path)?))
}

pub fn digest_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    real_tree(path, false)?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn replace_report(path: &Path, body: &[u8]) -> Result<()> {
    real_tree(path, true)?;
    let parent = path.parent().ok_or("report has no parent")?;
    let temporary = parent.join(format!(
        ".controller-report-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(body)?;
    file.sync_all()?;
    drop(file);
    // Even identical-content retries must republish and sync before the final
    // teardown intent is archived. A leftover temporary is not publication.
    fs::rename(&temporary, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

// Immutable receipts are never replaced by a later invocation. fsync the parent
// as well as the content so cleanup can resume after an interrupted operation.
pub fn seal<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    real_tree(path, true)?;
    let temporary = path.with_extension(format!(
        "pending-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    // Publish atomically without overwriting an earlier immutable receipt.
    fs::hard_link(&temporary, path)?;
    File::open(path.parent().ok_or("receipt has no parent")?)?.sync_all()?;
    fs::remove_file(temporary)?;
    Ok(())
}

pub fn expected_rows(path: &Path) -> Result<Value> {
    #[derive(Deserialize)]
    struct Order {
        order_id: i64,
        customer: String,
        amount: i64,
    }
    let mut rows = Vec::new();
    for record in csv::Reader::from_path(path)?.deserialize() {
        let order: Order = record?;
        rows.push((order.order_id, order.customer, order.amount));
    }
    rows.sort();
    if rows.len() != 3 || rows.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err("minimal fixture must contain three distinct order IDs".into());
    }
    Ok(Value::Array(
        rows.into_iter()
            .map(|(id, customer, amount)| json!([id, customer, amount]))
            .collect(),
    ))
}

pub fn correct(response: &Value, expected: &Value) -> bool {
    response
        .get("exceptions")
        .is_some_and(|v| v.as_array().is_some_and(Vec::is_empty))
        && response.pointer("/resultTable/rows") == Some(expected)
        && response.pointer("/resultTable/dataSchema/columnNames")
            == Some(&json!(["order_id", "customer", "amount"]))
        && response.pointer("/resultTable/dataSchema/columnDataTypes")
            == Some(&json!(["INT", "STRING", "INT"]))
        && response["numServersQueried"] == 1
        && response["numServersResponded"] == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> std::path::PathBuf {
        static NEXT_DIRECTORY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_DIRECTORY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-evidence-{}-{}-{sequence}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn report_replacement_is_atomic_and_identical_retry_republishes() {
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let root = directory();
        let path = root.join("report.json");
        fs::write(&path, b"original").unwrap();
        let mut previous = File::open(&path).unwrap();
        replace_report(&path, b"replacement").unwrap();
        let mut retained = String::new();
        previous.read_to_string(&mut retained).unwrap();
        assert_eq!(retained, "original");
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        let first = File::open(&path).unwrap();
        replace_report(&path, b"replacement").unwrap();
        assert_ne!(
            first.metadata().unwrap().ino(),
            fs::metadata(&path).unwrap().ino()
        );
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_setup_never_silently_replays_started_ingestion() {
        assert_eq!(
            setup_action(false, false, false, false).unwrap(),
            SetupAction::CreateTable
        );
        // AddTable succeeded, but the process stopped before starting ingestion.
        assert_eq!(
            setup_action(true, true, false, false).unwrap(),
            SetupAction::Ingest
        );
        // A started job without completion only permits independent readback.
        assert_eq!(
            setup_action(true, true, true, false).unwrap(),
            SetupAction::Reconcile
        );
        assert_eq!(
            setup_action(true, true, true, true).unwrap(),
            SetupAction::Verify
        );
        assert!(setup_action(true, false, false, false).is_err());
        assert!(setup_action(false, true, true, false).is_err());
    }

    #[test]
    fn independent_verification_invocations_retain_both_native_responses() {
        let path = directory();
        record_verification(&path, &json!({"invocation":1})).unwrap();
        record_verification(&path, &json!({"invocation":2})).unwrap();
        let mut observations = Vec::new();
        for entry in fs::read_dir(&path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name().to_string_lossy().starts_with("verified-") {
                observations.push(
                    read::<Value>(&entry.path()).unwrap()["invocation"]
                        .as_i64()
                        .unwrap(),
                );
            }
        }
        observations.sort();
        assert_eq!(observations, [1, 2]);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn archive_reservation_rejects_unrelated_directory_and_resumes_publication() {
        let root = directory();
        let active = root.join("active");
        fs::create_dir(&active).unwrap();
        let intent = Teardown {
            source_sha256: "source".into(),
            archive: "123".into(),
            resources: Resources {
                containers: BTreeMap::new(),
                volumes: BTreeMap::new(),
                networks: BTreeMap::new(),
            },
        };
        for name in ["owner", "verified-down", "verified.json"] {
            seal(&active.join(name), &name).unwrap();
        }
        seal(&active.join("teardown-intent.json"), &intent).unwrap();
        let unrelated = root.join("unrelated");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("sentinel"), "keep").unwrap();
        assert!(reserve_archive(&unrelated, &intent, &active).is_err());
        assert_eq!(
            fs::read_to_string(unrelated.join("sentinel")).unwrap(),
            "keep"
        );
        // Checking only the final archive directory misses a linked parent.
        let retired = root.join("retired");
        std::os::unix::fs::symlink(&unrelated, &retired).unwrap();
        assert!(reserve_archive(&retired.join("123"), &intent, &active).is_err());
        assert!(!unrelated.join("123").exists());
        assert_eq!(
            fs::read_to_string(unrelated.join("sentinel")).unwrap(),
            "keep"
        );
        let archive = root.join("archive");
        let reserved = reserve_archive(&archive, &intent, &active).unwrap();
        // Simulate interruption after no-clobber publication but before unlink.
        fs::hard_link(active.join("verified-down"), archive.join("verified-down")).unwrap();
        reserve_archive(&archive, &intent, &active).unwrap();
        archive_file(
            &active.join("verified-down"),
            &archive.join("verified-down"),
            &reserved.files["verified-down"],
        )
        .unwrap();
        archive_file(
            &active.join("verified-down"),
            &archive.join("verified-down"),
            &reserved.files["verified-down"],
        )
        .unwrap();
        fs::write(archive.join("owner"), "foreign").unwrap();
        assert!(reserve_archive(&archive, &intent, &active).is_err());
        assert!(
            archive_file(
                &active.join("owner"),
                &archive.join("owner"),
                &reserved.files["owner"]
            )
            .is_err()
        );
        assert!(active.join("owner").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exact_oracle_rejects_wrong_fields_extra_rows_and_exceptions() {
        let expected = json!([[1, "alice", 125], [2, "bob", 250], [3, "alice", 375]]);
        let valid = json!({"exceptions":[], "numServersQueried":1, "numServersResponded":1, "resultTable":{"dataSchema":{"columnNames":["order_id","customer","amount"],"columnDataTypes":["INT","STRING","INT"]},"rows":expected}});
        assert!(correct(&valid, &expected));
        for rows in [
            json!([[1, "alice", 124], [2, "bob", 250], [3, "alice", 375]]),
            json!([
                [1, "wrong-customer", 125],
                [2, "bob", 250],
                [3, "alice", 375]
            ]),
            json!([[1, "alice", 125], [2, "bob", 250]]),
            json!([
                [1, "alice", 125],
                [2, "bob", 250],
                [3, "alice", 375],
                [4, "extra", 1]
            ]),
        ] {
            let mut invalid = valid.clone();
            invalid["resultTable"]["rows"] = rows;
            assert!(!correct(&invalid, &expected));
        }
        for pointer in [
            "/numServersResponded",
            "/resultTable/dataSchema/columnNames",
            "/resultTable/dataSchema/columnDataTypes",
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(pointer).unwrap() = Value::Null;
            assert!(!correct(&invalid, &expected));
        }
        for response in [
            json!({"exceptions":[],"resultTable":{"rows":[[1,"alice",124],[2,"bob",250],[3,"alice",375]]}}),
            json!({"exceptions":[{"message":"failed"}],"resultTable":{"rows":expected}}),
            json!({"exceptions":[],"resultTable":{"rows":[[1,"alice",125]]}}),
            json!({"resultTable":{"rows":expected}}),
        ] {
            assert!(!correct(&response, &expected));
        }
    }

    #[test]
    fn cleanup_accepts_missing_resources_but_never_replacement_or_unknown() {
        let owned = Resources {
            containers: [("server".into(), "a".repeat(64))].into(),
            volumes: [("pinot-single-node_server".into(), "created-first".into())].into(),
            networks: BTreeMap::new(),
        };
        let mut remaining = owned.clone();
        remaining.containers.clear();
        assert!(owned.accepts_remaining(&remaining));
        remaining
            .volumes
            .insert("pinot-single-node_server".into(), "replacement".into());
        assert!(!owned.accepts_remaining(&remaining));
        remaining.volumes = [("unknown".into(), "created-first".into())].into();
        assert!(!owned.accepts_remaining(&remaining));
        assert!(owned.validate_complete().is_err());
    }

    #[test]
    fn immutable_receipt_cannot_be_overwritten() {
        let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pinot-seal-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("receipt");
        seal(&path, &"original").unwrap();
        assert!(seal(&path, &"replacement").is_err());
        assert_eq!(read::<String>(&path).unwrap(), "original");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn linked_evidence_and_build_ancestors_are_refused_without_foreign_writes() {
        let root = directory();
        let foreign = root.join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("sentinel"), b"preserve").unwrap();
        let linked = root.join("linked");
        std::os::unix::fs::symlink(&foreign, &linked).unwrap();
        assert!(seal(&linked.join("receipt"), &true).is_err());
        assert!(replace_report(&linked.join("report"), b"replacement").is_err());
        assert!(crate::process::lock(&linked.join("lock")).is_err());
        assert!(digest(&linked.join("sentinel")).is_err());
        let results = root.join("results");
        fs::create_dir(&results).unwrap();
        std::os::unix::fs::symlink(foreign.join("sentinel"), results.join("verified.json"))
            .unwrap();
        assert!(record_verification(&results, &json!({"passed":true})).is_err());
        assert_eq!(fs::read_dir(&results).unwrap().count(), 1);
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let outcome = std::process::Command::new("sh")
            .arg("deployment-controller/scripts/build-guard.sh")
            .current_dir(example)
            .env("CARGO_HOME", root.join("cargo-home"))
            .env("CARGO_TARGET_DIR", linked.join("target"))
            .output()
            .unwrap();
        assert!(!outcome.status.success());
        assert!(String::from_utf8_lossy(&outcome.stderr).contains("Cargo ancestry"));
        assert_eq!(fs::read_dir(&foreign).unwrap().count(), 1);
        assert_eq!(fs::read(foreign.join("sentinel")).unwrap(), b"preserve");
        fs::remove_dir_all(root).unwrap();
    }
}
