//! DRAFT: admission core for the one preserved, never-launched crash case.
//! Observation capture and C++ selection integration require independent review.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path},
};
const PINS: &str = include_str!("prelaunch-case.json");
fn refuse(message: impl ToString) -> io::Error {
    io::Error::other(message.to_string())
}
fn regular(root: &Path, relative: &str) -> io::Result<Vec<u8>> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(refuse("Normalized relative prelaunch evidence required"));
    }
    let full = root.join(path);
    for ancestor in full.ancestors() {
        if fs::symlink_metadata(ancestor)?.file_type().is_symlink() {
            return Err(refuse("Linked prelaunch evidence"));
        }
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&full)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() > 64 * 1024 * 1024 {
        return Err(refuse("Invalid prelaunch evidence type/size"));
    }
    let mut bytes = Vec::new();
    (&mut file).take(before.len() + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    let named = fs::symlink_metadata(&full)?;
    let stamp = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if stamp(&before) != stamp(&after)
        || stamp(&before) != stamp(&named)
        || bytes.len() as u64 != before.len()
    {
        return Err(refuse("Prelaunch evidence changed during read"));
    }
    Ok(bytes)
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn document(root: &Path, name: &str) -> io::Result<Value> {
    serde_json::from_slice(&regular(root, name)?).map_err(refuse)
}
fn inventory(
    root: &Path,
    directory: &str,
    output: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    let path = root.join(directory);
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(refuse(
                "Linked or non-directory prelaunch inventory ancestry",
            ));
        }
    }
    for entry in fs::read_dir(&path)? {
        let path = entry?.path();
        let name = path
            .strip_prefix(root)
            .map_err(refuse)?
            .to_str()
            .ok_or_else(|| refuse("Non UTF8 evidence"))?
            .to_owned();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(refuse("Linked prelaunch inventory"));
        }
        if metadata.is_dir() {
            inventory(root, &name, output)?;
        } else {
            output.insert(name.clone(), digest(&regular(root, &name)?));
        }
    }
    Ok(())
}
#[derive(Deserialize)]
struct Pins {
    case: String,
    suite: String,
    source_sha256: BTreeMap<String, String>,
    raw_sha256: BTreeMap<String, String>,
    disk_test: DiskPin,
    source_checkpoint: String,
    source_checkpoint_scope: String,
    verification_helper_sha256: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct DiskPin {
    path: String,
    sha256: String,
    dataset_guid: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observations {
    pub source_archive: String,
    pub tools_image: ToolsImage,
    pub endpoint: String,
    pub daemon_id: String,
    pub fixture: Value,
    pub controller: ControllerAbsence,
    pub old_primary: PrimaryStopped,
    pub observed_utc_ns: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsImage {
    pub id: String,
    pub source_sha256: BTreeMap<String, String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControllerAbsence {
    pub lookup_exit_code: i32,
    pub lookup_complete: bool,
    pub name: String,
    pub all_ids: Vec<String>,
    pub daemon_id: String,
    pub fixture: Value,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PrimaryStopped {
    StoppedVm {
        id: String,
        running: bool,
        pid: u64,
    },
    RunningVm {
        id: String,
        running: bool,
        main_pid: String,
        service: String,
        processes: Processes,
    },
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Processes {
    pub healthy_proc_listing: bool,
    pub helpers: Vec<Value>,
    pub servers: Vec<Value>,
}
/// This returns a review plan, never deletion or archive acceptance authority.
/// Capture provenance must be supplied by the reviewed native collector before
/// a disposition may be published/consumed by existing archive authority.
pub fn review(root: &Path, observed: &Observations) -> io::Result<Value> {
    let pins: Pins = serde_json::from_str(PINS).map_err(refuse)?;
    review_with_pins(root, observed, &pins)
}
fn review_with_pins(root: &Path, observed: &Observations, pins: &Pins) -> io::Result<Value> {
    if !root.is_absolute()
        || root.canonicalize()? != root
        || root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(refuse("Owned physical fixture root required"));
    }
    if !observed
        .tools_image
        .id
        .strip_prefix("sha256:")
        .is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        || observed.tools_image.source_sha256 != pins.verification_helper_sha256
    {
        return Err(refuse(
            "Capture-producing immutable image/source proof differs",
        ));
    }
    for (name, expected) in &pins.source_sha256 {
        if digest(&regular(
            root,
            &format!("{}/{name}", observed.source_archive),
        )?) != *expected
        {
            return Err(refuse("Frozen original source changed"));
        }
    }
    let mut actual = BTreeMap::new();
    inventory(root, &pins.case, &mut actual)?;
    inventory(root, &pins.suite, &mut actual)?;
    if actual != pins.raw_sha256 {
        return Err(refuse(
            "Original prelaunch evidence inventory changed; ACK/actor-bearing additions cannot be disposed",
        ));
    }
    let config = document(root, &format!("{}/config.json", pins.case))?;
    if config["source_sha256"] != serde_json::to_value(&pins.source_sha256).map_err(refuse)? {
        return Err(refuse("Original prelaunch source roster differs"));
    }
    let id = Path::new(&pins.case).file_name().unwrap().to_str().unwrap();
    let table = format!("live_{id}");
    if config["table"] != table {
        return Err(refuse("Prelaunch case/table mismatch"));
    }
    let failure = document(root, &format!("{}/failure.json", pins.suite))?;
    if failure["passed"] != false
        || failure["steps"].as_array().is_none_or(|s| s.len() != 2)
        || failure["steps"][0]["target"] != "disk-test"
        || failure["steps"][0]["exit_code"] != 0
        || failure["steps"][1]["target"] != "crash-test"
        || failure["steps"][1]["exit_code"] != 2
    {
        return Err(refuse("Not the preserved prelaunch wrapper failure"));
    }
    let log = regular(root, &format!("{}/crash-test.log", pins.suite))?;
    if !String::from_utf8_lossy(&log)
        .contains("FileNotFoundError: [Errno 2] No such file or directory: 'sysctl'")
    {
        return Err(refuse("Missing original prelaunch failure mechanism"));
    }
    if observed.observed_utc_ns == 0
        || !observed.endpoint.starts_with("unix:///")
        || observed.endpoint.contains("/../")
        || observed.daemon_id.is_empty()
        || !observed.fixture.is_object()
        || observed.fixture.as_object().unwrap().is_empty()
    {
        return Err(refuse("Missing local fixture observation"));
    }
    if observed.controller.lookup_exit_code != 0
        || !observed.controller.lookup_complete
        || observed.controller.name != format!("duckdb-zfs-recovery-live-{id}")
        || !observed.controller.all_ids.is_empty()
        || observed.controller.daemon_id != observed.daemon_id
        || observed.controller.fixture != observed.fixture
    {
        return Err(refuse(
            "Controller absence is foreign, ambiguous or unproven",
        ));
    }
    let disk_bytes = regular(root, &pins.disk_test.path)?;
    let disk: Value = serde_json::from_slice(&disk_bytes).map_err(refuse)?;
    if digest(&disk_bytes) != pins.disk_test.sha256
        || disk["dataset_guid"].as_str() != Some(&pins.disk_test.dataset_guid)
    {
        return Err(refuse("Original disk-test generation changed"));
    }
    let full_id = |v: &str| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let closed = match &observed.old_primary {
        PrimaryStopped::StoppedVm { id, running, pid } => full_id(id) && !running && *pid == 0,
        PrimaryStopped::RunningVm {
            id,
            running,
            main_pid,
            service,
            processes,
        } => {
            full_id(id)
                && *running
                && main_pid == "0"
                && service == "inactive"
                && processes.healthy_proc_listing
                && processes.helpers.is_empty()
                && processes.servers.is_empty()
        }
    };
    if !closed {
        return Err(refuse(
            "Old-primary closure is unproven; candidate cannot open native clones",
        ));
    }

    Ok(
        json!({"status":"failed-before-launch-candidate","passed":false,"case":pins.case,"suite":pins.suite,"original_sha256":pins.raw_sha256,"original_source_sha256":pins.source_sha256,"source_checkpoint":pins.source_checkpoint,"source_checkpoint_scope":pins.source_checkpoint_scope,"observations":observed,"intended_dataset_guid":pins.disk_test.dataset_guid,"disk_test_sha256":pins.disk_test.sha256,"requires_authority_review":true,"scope":"Non-authorizing candidate. SAME native archive replay must prove intended clone inventory omits this table and validate every normal ACK/body before any final disposition."}),
    )
}
pub fn info() -> Value {
    serde_json::from_str(PINS).expect("compiled prelaunch pins")
}
/// Copy original source bytes, never substitute today's source for the snapshot.
pub fn preserve_sources(root: &Path, source: &str, target: &str) -> io::Result<()> {
    let pins: Pins = serde_json::from_str(PINS).map_err(refuse)?;
    let mut bytes = Vec::new();
    for (name, expected) in &pins.source_sha256 {
        let body = regular(root, &format!("{source}/{name}"))?;
        if digest(&body) != *expected {
            return Err(refuse("Original source snapshot differs"));
        }
        bytes.push((name.clone(), body));
    }
    for (name, body) in bytes {
        let relative = format!("{target}/{name}");
        let path = root.join(&relative);
        crate::workflow::owned_directories(root, path.parent().unwrap())?;
        if path.exists() {
            if regular(root, &relative)? != body {
                return Err(refuse(
                    "Preserved source already exists with different bytes",
                ));
            }
        } else {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(&body)?;
            file.sync_all()?;
            File::open(path.parent().unwrap())?.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic policy exercises the same private core; public review always
    // obtains its policy exclusively from the compiled recording manifest.
    fn fixture() -> (tempfile::TempDir, Observations, Pins) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let source_sha256 =
            BTreeMap::from([("app/example.rs".into(), digest(b"original source\n"))]);
        let case = "results/fixture/live/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let suite = "results/fixture/full-suite-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned();
        let config = serde_json::to_vec(&json!({
            "table":"live_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source_sha256":source_sha256
        }))
        .unwrap();
        let failure = serde_json::to_vec(&json!({"passed":false,"steps":[
            {"target":"disk-test","exit_code":0},
            {"target":"crash-test","exit_code":2}
        ]}))
        .unwrap();
        let disk = serde_json::to_vec(&json!({"dataset_guid":"123456789"})).unwrap();
        let raw = BTreeMap::from([
            (format!("{case}/config.json"), config),
            (format!("{suite}/failure.json"), failure),
            (
                format!("{suite}/crash-test.log"),
                b"FileNotFoundError: [Errno 2] No such file or directory: 'sysctl'\n".to_vec(),
            ),
        ]);
        let extra_files = BTreeMap::from([
            (
                "source-archive/app/example.rs".to_owned(),
                b"original source\n".to_vec(),
            ),
            ("results/fixture/disk-test.json".to_owned(), disk.clone()),
        ]);
        for (name, bytes) in raw.iter().chain(extra_files.iter()) {
            let target = root.join(name);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, bytes).unwrap();
        }
        let pins = Pins {
            case,
            suite,
            source_sha256,
            raw_sha256: raw
                .iter()
                .map(|(name, bytes)| (name.clone(), digest(bytes)))
                .collect(),
            disk_test: DiskPin {
                path: "results/fixture/disk-test.json".into(),
                sha256: digest(&disk),
                dataset_guid: "123456789".into(),
            },
            source_checkpoint: "synthetic-checkpoint".into(),
            source_checkpoint_scope: "Synthetic test policy, never production authority".into(),
            verification_helper_sha256: BTreeMap::from([("example.rs".into(), digest(b"helper"))]),
        };
        let fixture = json!({"primary":"projected-volume-A","standby":"projected-volume-B"});
        let observations = Observations {
            source_archive: "source-archive".into(),
            tools_image: ToolsImage {
                id: format!("sha256:{}", "a".repeat(64)),
                source_sha256: pins.verification_helper_sha256.clone(),
            },
            endpoint: "unix:///projected.sock".into(),
            daemon_id: "projected-daemon".into(),
            fixture: fixture.clone(),
            controller: ControllerAbsence {
                lookup_exit_code: 0,
                lookup_complete: true,
                name: "duckdb-zfs-recovery-live-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                all_ids: vec![],
                daemon_id: "projected-daemon".into(),
                fixture: fixture.clone(),
            },
            old_primary: PrimaryStopped::RunningVm {
                id: "a".repeat(64),
                running: true,
                main_pid: "0".into(),
                service: "inactive".into(),
                processes: Processes {
                    healthy_proc_listing: true,
                    helpers: vec![],
                    servers: vec![],
                },
            },
            observed_utc_ns: 1,
        };
        (temporary, observations, pins)
    }
    #[test]
    fn synthetic_failure_only_yields_non_authorizing_review_plan() {
        let (directory, observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        let plan = review_with_pins(&root, &observed, &pins).unwrap();
        assert_eq!(plan["passed"], false);
        assert_eq!(plan["requires_authority_review"], true);
        assert!(
            review(&root, &observed).is_err(),
            "Synthetic policy cannot enter public review"
        );
    }
    #[test]
    fn stopped_owned_vm_is_candidate_only_and_nonzero_pid_refuses() {
        let (directory, mut observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        observed.old_primary = PrimaryStopped::StoppedVm {
            id: "a".repeat(64),
            running: false,
            pid: 0,
        };
        let value = review_with_pins(&root, &observed, &pins).unwrap();
        assert_eq!(value["passed"], false);
        assert_eq!(value["requires_authority_review"], true);
        observed.old_primary = PrimaryStopped::StoppedVm {
            id: "a".repeat(64),
            running: false,
            pid: 999,
        };
        assert!(review_with_pins(&root, &observed, &pins).is_err());
    }
    #[test]
    fn ack_actor_or_generation_additions_cannot_be_disposed() {
        for name in [
            "writer-0.jsonl",
            "reader.jsonl",
            "generation.json",
            "controller-started.json",
            "result.json",
            "launch.json",
            "launch-unresolved.json",
            "nested/hidden-writer-ack.jsonl",
        ] {
            let (directory, observed, pins) = fixture();
            let root = directory.path().canonicalize().unwrap();
            let extra = root.join(&pins.case).join(name);
            fs::create_dir_all(extra.parent().unwrap()).unwrap();
            fs::write(extra, b"{\"stage\":\"ack\"}\n").unwrap();
            assert!(review_with_pins(&root, &observed, &pins).is_err(), "{name}");
        }
    }
    #[test]
    fn foreign_ambiguous_or_unfenced_observations_refuse() {
        let (directory, mut observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        observed.controller.all_ids.push("a".repeat(64));
        assert!(review_with_pins(&root, &observed, &pins).is_err());
        observed.controller.all_ids.clear();
        observed.controller.lookup_exit_code = 1;
        assert!(review_with_pins(&root, &observed, &pins).is_err());
        observed.controller.lookup_exit_code = 0;
        observed.controller.lookup_complete = false;
        assert!(review_with_pins(&root, &observed, &pins).is_err());
        observed.controller.lookup_complete = true;
        observed.controller.daemon_id = "foreign".into();
        assert!(review_with_pins(&root, &observed, &pins).is_err());
        observed.controller.daemon_id = observed.daemon_id.clone();
        if let PrimaryStopped::RunningVm { processes, .. } = &mut observed.old_primary {
            processes.servers.push(json!({"pid":123}));
        }
        assert!(review_with_pins(&root, &observed, &pins).is_err());
    }
    #[test]
    fn linked_case_directory_is_refused_before_external_traversal() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (directory, observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        fs::write(foreign.path().join("private"), b"must never be inspected").unwrap();
        let case = root.join(&pins.case);
        fs::rename(&case, case.with_extension("preserved")).unwrap();
        symlink(foreign.path(), &case).unwrap();
        fs::set_permissions(foreign.path(), fs::Permissions::from_mode(0o000)).unwrap();
        let outcome = review_with_pins(&root, &observed, &pins);
        fs::set_permissions(foreign.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            outcome
                .unwrap_err()
                .to_string()
                .contains("inventory ancestry")
        );
        assert_eq!(
            fs::read(foreign.path().join("private")).unwrap(),
            b"must never be inspected"
        );
    }
    #[test]
    fn changed_source_raw_or_linked_fixture_refuse() {
        use std::os::unix::fs::symlink;
        let (directory, observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        let name = pins.source_sha256.keys().next().unwrap();
        let path = root.join("source-archive").join(name);
        fs::write(path, b"changed").unwrap();
        assert!(review_with_pins(&root, &observed, &pins).is_err());
        for disk in [false, true] {
            let (directory, observed, pins) = fixture();
            let root = directory.path().canonicalize().unwrap();
            let relative = if disk {
                pins.disk_test.path.clone()
            } else {
                format!("{}/config.json", pins.case)
            };
            fs::write(root.join(relative), b"{}\n").unwrap();
            assert!(review_with_pins(&root, &observed, &pins).is_err());
        }
        let (directory, observed, pins) = fixture();
        let root = directory.path().canonicalize().unwrap();
        let target = root.join(&pins.case).join("config.json");
        fs::remove_file(&target).unwrap();
        symlink("/dev/null", target).unwrap();
        assert!(review_with_pins(&root, &observed, &pins).is_err());
    }
}
