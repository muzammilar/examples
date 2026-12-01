use super::*;
use serde_json::json;
use std::{collections::BTreeMap, os::unix::fs::symlink};

fn save(path: &Path, value: Value) -> io::Result<()> {
    fs::write(path, value.to_string())
}

#[test]
fn recorded_failure_wrong_body_and_incomplete_recovery_do_not_qualify() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path();
    save(&path.join("failure.json"), json!({}))?;
    assert!(
        case::summarize(path)
            .unwrap_err()
            .to_string()
            .contains("Failed case")
    );
    fs::remove_file(path.join("failure.json"))?;
    save(
        &path.join("immutable-ack.json"),
        json!({"bytes":10,"sha256":"correct"}),
    )?;
    save(
        &path.join("result.json"),
        json!({"read_summary":{"baseline":{"ok":1,"fail":0,"mismatch":0,"mean_ms":0.001,"p50_ms":0.001,"p99_ms":0.001,"scope":"Complete 64 MiB SHA256 read, including hashing; shared guest monotonic clock bounds native-action overlap. Small-sample p99 is effectively maximum."}}}),
    )?;
    let mut record = json!({"kind":"read","result":"ok","actual":{"bytes":10,"sha256":"wrong"},"phase_start":"baseline","phase_end":"baseline","elapsed_ns":1000,"started_monotonic_ns":1,"ended_monotonic_ns":1001});
    let history = path.join("reader.jsonl");
    let write = |record: &Value| {
        fs::write(
            &history,
            format!("{record}\n{{\"kind\":\"reader-stopped\"}}\n"),
        )
    };
    write(&record)?;
    assert!(
        case::summarize(path)
            .unwrap_err()
            .to_string()
            .contains("Immutable body differs")
    );
    record["actual"]["sha256"] = "correct".into();
    write(&record)?;
    assert!(
        case::summarize(path)
            .unwrap_err()
            .to_string()
            .contains("Missing continuous observation phase")
    );
    Ok(())
}

#[test]
fn reconstructed_source_roster_requires_all_hashes_and_regular_owned_paths() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let historical = root.join(".build/5cb54d0");
    let mut roster = BTreeMap::new();
    for name in [
        "Makefile",
        "docker-compose.yml",
        "vm/Dockerfile",
        "vm/boot.py",
        "app/evidence.py",
        "app/lab.py",
        "app/observe.py",
        "app/test_evidence.py",
        "app/test_lab.py",
        "run.py",
        "resources.py",
    ] {
        let path = historical.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, name)?;
        roster.insert(name.to_owned(), hex_digest(name.as_bytes()));
    }
    let source = owned_directory(root, &historical, ".build")?;
    cohort::verify_sources(&source, &roster, true)?;
    assert!(cohort::verify_sources(&source, &roster, false).is_err());
    let moved = historical.join("renamed.py");
    fs::rename(historical.join("run.py"), &moved)?;
    symlink(moved, historical.join("run.py"))?;
    assert!(cohort::verify_sources(&source, &roster, true).is_err());
    fs::remove_file(historical.join("run.py"))?;
    fs::write(historical.join("run.py"), b"spy.py")?;
    assert!(cohort::verify_sources(&source, &roster, true).is_err());
    roster.remove("run.py");
    assert!(cohort::verify_sources(&source, &roster, true).is_err());
    roster.remove("resources.py");
    fs::create_dir(source.join("scripts"))?;
    for name in ["scripts/run.py", "scripts/resources.py"] {
        fs::write(source.join(name), name)?;
        roster.insert(name.into(), hex_digest(name.as_bytes()));
    }
    cohort::verify_sources(&source, &roster, true)?;
    assert!(cohort::verify_sources(&source, &roster, false).is_err());
    roster.remove("scripts/resources.py");
    for name in cohort::NATIVE_RESOURCE_SOURCES {
        let path = source.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, name)?;
        roster.insert(name.into(), hex_digest(name.as_bytes()));
    }
    assert!(cohort::verify_sources(&source, &roster, false).is_err());
    cohort::verify_sources(&source, &roster, true)?;
    roster.remove("app/observe.py");
    for name in cohort::OBSERVER_SOURCES {
        let path = source.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, name)?;
        roster.insert((*name).into(), hex_digest(name.as_bytes()));
    }
    cohort::verify_sources(&source, &roster, false)?;
    // Earlier native observers had three locked inputs. Only explicit historical
    // replay can select that roster; a partial new roster is never sufficient.
    roster.remove("app/zfs-observe/build.rs");
    roster.remove("app/zfs-observe/src/evidence.rs");
    cohort::verify_sources(&source, &roster, true)?;
    assert!(cohort::verify_sources(&source, &roster, false).is_err());
    roster.insert(
        "app/zfs-observe/build.rs".into(),
        hex_digest(b"app/zfs-observe/build.rs"),
    );
    assert!(cohort::verify_sources(&source, &roster, true).is_err());
    Ok(())
}

#[test]
fn recursive_archive_framing_and_final_fences_must_be_complete() -> io::Result<()> {
    let summary = include_str!("../../../app/fixtures/recursive-stream-summary.txt");
    let snapshots = [
        "zfslab@evidence_2b48b602218a41de89d5fa916a29662f".into(),
        "zfslab/data@evidence_2b48b602218a41de89d5fa916a29662f".into(),
    ];
    assert!(cohort::native_stream_complete(
        summary,
        605_513_376,
        &snapshots
    ));
    assert!(!cohort::native_stream_complete(
        &summary.replace("END records = 4", "END records = 3"),
        605_513_376,
        &snapshots
    ));
    assert!(!cohort::native_stream_complete(
        summary,
        605_513_375,
        &snapshots
    ));
    let mut clean = json!({"healthy_runtime_lists":{"containers":[],"volumes":[],"networks":[],"image_tag":[]}});
    let mut fenced = json!({"source":{"exit_code":0,"stderr":"","pools":[]},"target":{"exit_code":0,"stderr":"","pools":["zfslab"]}});
    cohort::final_observations(&clean, &fenced)?;
    clean["healthy_runtime_lists"]["volumes"] = json!(["still-owned"]);
    assert!(cohort::final_observations(&clean, &fenced).is_err());
    clean["healthy_runtime_lists"]["volumes"] = json!([]);
    fenced["source"]["exit_code"] = 1.into();
    assert!(cohort::final_observations(&clean, &fenced).is_err());
    Ok(())
}

#[test]
fn optional_prior_probe_and_owned_report_path() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let probe = root.join("status-probe.json");
    assert_eq!(optional(&probe)?, Value::Null);
    save(&probe, json!({"result":"inconclusive"}))?;
    assert_eq!(optional(&probe)?["result"], "inconclusive");
    fs::create_dir(root.join("reports"))?;
    let report = root.join("reports/OBSERVER_RESULTS.json");
    publish(root, &json!({"passed":true}))?;
    assert_eq!(required::<Value>(&report)?["passed"], true);
    fs::remove_file(&report)?;
    symlink(&probe, &report)?;
    assert!(publish(root, &json!({"passed":false})).is_err());
    assert_eq!(optional(&probe)?["result"], "inconclusive");
    Ok(())
}
