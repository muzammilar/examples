//! Verify the saved recovery run, source roster, and independent pool archives.
use super::{
    case, entries, field, file, hash_file, hex_digest, invalid, number, optional,
    optional_directory, parse, read_bytes, require_dir, required, required_bytes, resources,
    select,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Component, Path},
};

const MIB: u64 = 1024 * 1024;
const COMMON_SOURCES: [&str; 8] = [
    "Makefile",
    "docker-compose.yml",
    "vm/Dockerfile",
    "vm/boot.py",
    "app/evidence.py",
    "app/lab.py",
    "app/test_evidence.py",
    "app/test_lab.py",
];
const LEGACY_OBSERVER_SOURCES: &[&str] = &[
    "app/zfs-observe/Cargo.toml",
    "app/zfs-observe/Cargo.lock",
    "app/zfs-observe/src/main.rs",
];
pub(super) const OBSERVER_SOURCES: &[&str] = &[
    "app/zfs-observe/Cargo.toml",
    "app/zfs-observe/Cargo.lock",
    "app/zfs-observe/build.rs",
    "app/zfs-observe/src/main.rs",
    "app/zfs-observe/src/evidence.rs",
];
pub(super) const NATIVE_RESOURCE_SOURCES: [&str; 7] = [
    "scripts/run.py",
    "scripts/recovery-report/Cargo.toml",
    "scripts/recovery-report/Cargo.lock",
    "scripts/recovery-report/src/main.rs",
    "scripts/recovery-report/src/case.rs",
    "scripts/recovery-report/src/cohort.rs",
    "scripts/recovery-report/src/resources.rs",
];

pub(super) fn verify_sources(
    root: &Path,
    sources: &BTreeMap<String, String>,
    historical: bool,
) -> io::Result<()> {
    let scripts: &[&str] = if historical && sources.contains_key("run.py") {
        &["run.py", "resources.py"]
    } else if historical && sources.contains_key("scripts/resources.py") {
        &["scripts/run.py", "scripts/resources.py"]
    } else {
        &NATIVE_RESOURCE_SOURCES
    };
    let observer = if historical && !sources.contains_key(LEGACY_OBSERVER_SOURCES[0]) {
        &["app/observe.py"]
    } else if historical
        && !sources.contains_key("app/zfs-observe/build.rs")
        && !sources.contains_key("app/zfs-observe/src/evidence.rs")
    {
        LEGACY_OBSERVER_SOURCES
    } else {
        OBSERVER_SOURCES
    };
    if COMMON_SOURCES
        .into_iter()
        .chain(scripts.iter().copied())
        .chain(observer.iter().copied())
        .any(|name| !sources.contains_key(name))
    {
        return Err(invalid(
            "Runtime source roster is incomplete or from the pre-relocation layout; use its verified historical SOURCE_ROOT",
        ));
    }
    for (name, digest) in sources {
        let mut path = root.to_owned();
        let mut parts = Path::new(name).components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(part) = part else {
                return Err(invalid("Runtime source path escapes its root"));
            };
            path.push(part);
            if parts.peek().is_some() {
                require_dir(&path)?;
            }
        }
        if hex_digest(&required_bytes(&path)?) != *digest {
            return Err(invalid(format!("Tested runtime source changed: {name}")));
        }
    }
    Ok(())
}

fn run(path: &Path, source_root: &Path, historical: bool) -> io::Result<Value> {
    require_dir(path)?;
    let id = path
        .file_name()
        .and_then(|id| id.to_str())
        .ok_or_else(|| invalid("Invalid run ID"))?;
    let completion: Value = required(&path.join("completion.json"))?;
    if number(&completion, "exit_code")? != 0
        || completion["sampler_stopped"] != true
        || !completion["sampling_errors"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return Err(invalid("Lifecycle/resource recorder failed"));
    }
    let sources: BTreeMap<String, String> = required(&path.join("sources.json"))?;
    verify_sources(source_root, &sources, historical)?;
    let environment: Value = required(&path.join("environment.json"))?;
    let mut header = select(
        &environment,
        &["host_system", "host_architecture", "host_kernel", "scope"],
    )?;
    header.insert(
        "members_at_start".into(),
        field(&environment, "members")?.clone(),
    );
    let totals = required::<Value>(&path.join("resource-summary.json"))?;
    let phases = required::<Value>(&path.join("case-phase-resources.json"))?;
    if sources.contains_key("scripts/recovery-report/src/resources.rs") {
        let digest = field(&environment, "resource_reducer_sha256")?;
        if !digest.as_str().is_some_and(resources::sha256) {
            return Err(invalid("Missing native resource reducer digest"));
        }
        resources::verify_saved(path, &totals, &phases)?;
        header.insert("resource_reducer_sha256".into(), digest.clone());
    }
    header.insert(
        "docker".into(),
        Value::Object(select(
            field(&environment, "docker")?,
            &[
                "ServerVersion",
                "KernelVersion",
                "Architecture",
                "NCPU",
                "MemTotal",
                "CgroupVersion",
            ],
        )?),
    );
    Ok(json!({
        "id":id,"completion":completion,"sources":sources,"environment":header,
        "resources":totals,
        "phases":phases,
        "host_controller":optional(&path.join("host-controller-resources.json"))?,
        "teardown":optional(&path.join("teardown-verification.json"))?,
    }))
}

fn empty_list(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

pub(super) fn final_observations(cleanup: &Value, fencing: &Value) -> io::Result<()> {
    let owned = field(cleanup, "healthy_runtime_lists")?
        .as_object()
        .ok_or_else(|| invalid("Expected healthy runtime listings"))?;
    if owned.len() != 4
        || ["containers", "volumes", "networks", "image_tag"]
            .into_iter()
            .any(|key| !owned.get(key).is_some_and(empty_list))
    {
        return Err(invalid(
            "Healthy native listings do not prove complete owned cleanup",
        ));
    }
    for (role, expected) in [("source", json!([])), ("target", json!(["zfslab"]))] {
        let observation = field(fencing, role)?;
        if number(observation, "exit_code")? != 0
            || observation["stderr"] != ""
            || observation["pools"] != expected
        {
            return Err(invalid(
                "Healthy native source fencing/target ownership is not proven",
            ));
        }
    }
    Ok(())
}

fn replication(value: &Value, baseline_bytes: u64) -> io::Result<()> {
    let baseline = field(value, "baseline")?;
    let delta = field(value, "delta")?;
    let interrupted = field(value, "interrupted")?;
    let resumed = field(value, "resumed")?;
    if value["clone"] != json!({"payload":baseline,"delta":delta})
        || number(baseline, "bytes")? != baseline_bytes
        || number(delta, "bytes")? != 64 * MIB
        || value["source_pool_exported"] != true
        || number(value, "replicated_bytes_missing")? != 0
        || number(value, "unreplicated_tail_absent_bytes")? != 64 * MIB
        || number(value, "new_promoted_bytes_verified")? != 64 * MIB
        || interrupted["interrupted"] != true
        || number(interrupted, "bytes")? != 65536
        || resumed["interrupted"] != false
        || number(resumed, "bytes")? == 0
    {
        return Err(invalid(
            "Snapshot replication/resume/promotion evidence differs from its contract",
        ));
    }
    Ok(())
}

pub(super) fn native_stream_complete(summary: &str, bytes: u64, snapshots: &[String]) -> bool {
    if summary.contains("Expected checksum differs")
        || summary.contains("Incorrect checksum")
        || snapshots.is_empty()
    {
        return false;
    }
    let mut begin = None;
    let mut end = None;
    let mut length = None;
    let (mut headers, mut compounds) = (0_u64, 0_u64);
    let mut names = BTreeSet::new();
    let numeric = |value: &str| {
        value
            .split_ascii_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok())
    };
    for line in summary.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("hdrtype = ") {
            match numeric(value) {
                Some(1) => {}
                Some(2) => compounds += 1,
                _ => return false,
            }
            headers += 1;
        } else if let Some(value) = line.strip_prefix("toname = ") {
            names.extend(value.split_ascii_whitespace().next());
        } else if let Some(value) = line.strip_prefix("Total DRR_BEGIN records = ") {
            begin = numeric(value);
        } else if let Some(value) = line.strip_prefix("Total DRR_END records = ") {
            end = numeric(value);
        } else if let Some(value) = line.strip_prefix("Total stream length = ") {
            length = numeric(value);
        }
    }
    headers > 0
        && begin == Some(headers)
        && end == Some(headers + compounds)
        && length == Some(bytes)
        && snapshots.iter().all(|name| names.contains(name.as_str()))
}

fn archives(folder: &Path) -> io::Result<Vec<Value>> {
    let mut result = Vec::new();
    for path in entries(&folder.join("pool-archives"))? {
        require_dir(&path)?;
        let Some(proof) = read_bytes(&path.join("verified.json"))? else {
            continue;
        };
        let proof: Value = parse(&proof, &path.join("verified.json"))?;
        let expected = number(&proof, "bytes")?;
        let snapshots: Vec<String> =
            serde_json::from_value(field(&proof, "dataset_snapshots")?.clone())
                .map_err(io::Error::other)?;
        if number(&proof, "native_stream_check_exit_code")? != 0
            || !proof["native_stream_summary"]
                .as_str()
                .is_some_and(|summary| native_stream_complete(summary, expected, &snapshots))
        {
            return Err(invalid("Saved native stream check is incomplete or failed"));
        }
        let archive = path.join("pool.zfs");
        let mut file = file(&archive)?
            .ok_or_else(|| invalid(format!("Missing native archive: {}", archive.display())))?;
        if file.metadata()?.len() != expected {
            return Err(invalid(format!(
                "Native archive length changed: {}",
                archive.display()
            )));
        }
        let (size, digest) = hash_file(&mut file)?;
        if size != expected || proof["sha256"] != digest {
            return Err(invalid(format!(
                "Preserved native archive changed: {}",
                archive.display()
            )));
        }
        result.push(Value::Object(select(
            &proof,
            &[
                "node",
                "snapshot",
                "dataset_snapshots",
                "bytes",
                "sha256",
                "native_stream_check_exit_code",
                "scope",
            ],
        )?));
    }
    if result.is_empty() {
        return Err(invalid("No preserved native pool evidence"));
    }
    Ok(result)
}

pub(super) fn summarize(
    folder: &Path,
    source_root: &Path,
    historical: bool,
) -> io::Result<Map<String, Value>> {
    let cases = entries(&folder.join("cases"))?
        .iter()
        .map(|path| {
            case::summarize(path).map_err(|error| invalid(format!("{}: {error}", path.display())))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let layouts = cases
        .iter()
        .map(|case| case["config"]["layout"].as_str())
        .collect::<BTreeSet<_>>();
    if layouts != BTreeSet::from([Some("mirror"), Some("raidz2")]) {
        return Err(invalid("Require both mirror and RAIDZ2 observations"));
    }
    let runs = entries(&folder.join("runs"))?
        .iter()
        .map(|path| {
            run(path, source_root, historical)
                .map_err(|error| invalid(format!("{}: {error}", path.display())))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if !runs.iter().any(|run| {
        run["teardown"]
            .as_object()
            .is_some_and(|lists| !lists.is_empty() && lists.values().all(empty_list))
    }) {
        return Err(invalid("Healthy runtime teardown verification missing"));
    }
    let replication_path = folder.join("replication.json");
    let replica_bytes = required_bytes(&replication_path)?;
    let replica: Value = parse(&replica_bytes, &replication_path)?;
    let baseline_bytes = number(&cases[0]["config"], "data_mib")?
        .checked_mul(MIB)
        .ok_or_else(|| invalid("Invalid baseline size"))?;
    replication(&replica, baseline_bytes)?;
    let cleanup: Value = required(&folder.join("post-cleanup.json"))?;
    let fencing: Value = required(&folder.join("post-promotion-fencing.json"))?;
    final_observations(&cleanup, &fencing)?;

    let mut report = Map::new();
    for (key, artifact) in [
        ("hardware", "hardware.json"),
        ("native_versions", "versions.json"),
        ("effective_arc_observation", "arc-effective.json"),
        ("effective_limits_observation", "effective-limits.json"),
        ("network_lifetime_observation", "network-lifetime.json"),
    ] {
        report.insert(key.into(), required(&folder.join(artifact))?);
    }
    report.insert(
        "controller_exclusion".into(),
        optional(&folder.join("controller-exclusion-verified.json"))?,
    );
    report.insert(
        "earlier_failed_attempt".into(),
        optional(&folder.join("prior-attempt.json"))?,
    );
    let auxiliary = folder.join("auxiliary-attempts");
    report.insert(
        "auxiliary_inconclusive_attempt".into(),
        if optional_directory(&auxiliary)? {
            optional(&auxiliary.join("status-probe.json"))?
        } else {
            Value::Null
        },
    );
    report.insert("cases".into(), json!(cases));
    report.insert("runs".into(), json!(runs));
    report.insert("replication".into(), replica);
    report.insert(
        "replication_raw_sha256".into(),
        hex_digest(&replica_bytes).into(),
    );
    report.insert("post_promotion_fencing".into(), fencing);
    report.insert("post_cleanup".into(), cleanup);
    report.insert("native_archives".into(), json!(archives(folder)?));
    report.insert("passed".into(), true.into());
    report.insert("scope".into(),"Functional mirror/RAIDZ2 immutable-reader and active-fio recovery observations. Software emulation/shared host and concurrent independent functional lanes; no comparative throughput winner, independent-host durability, per-flush external ACK, native-stream restore or continuous replication qualification. Native send archives are re-hashed here; prior zstream checksum results are preserved, not replaced by a restore claim.".into());
    Ok(report)
}
