use super::*;
use std::time::{Duration, SystemTime};
fn write(path: &Path, value: &Value) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, serde_json::to_vec(value).unwrap())
}
fn fixture() -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    for (name, value) in [
        (
            "fault-history.json",
            json!([{"acked":true,"object":{"key":"ack"}},{"acked":false}]),
        ),
        ("manifest.json", json!([{"key":"base"}])),
        (
            "reconciliation.json",
            json!({"objects_verified":3,"missing_acknowledged_keys":[],"corrupt_objects":0,"stale_versions":[],"extra_or_duplicate_keys":[]}),
        ),
        ("physical-baseline.json", json!([{"block":"one"}])),
        (
            "physical-recovery.json",
            json!({"baseline_blocks":1,"missing_native_replicas":0,"misplaced_live_blocks":0,"corrupt_blocks":0,"integer":9007199254740993_u64,"timing":0.13787408300413517}),
        ),
        ("fixture.json", json!({"id":"fixture-original"})),
    ] {
        write(&root.path().join(name), &value)?;
    }
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for name in [
        "fault-history.json",
        "reconciliation.json",
        "physical-baseline.json",
        "physical-recovery.json",
    ] {
        File::open(root.path().join(name))?.set_modified(time)?;
    }
    Ok(root)
}
fn passing_case(root: &Path) -> Result<std::path::PathBuf> {
    let case = root.join("fault-z");
    write(&case.join("status.json"), &json!({"passed":true}))?;
    write(
        &case.join("result.json"),
        &json!({"target":"garage0","mode":"disk","writer":{"ack":7},"reader":{"get":8},"longest_read_completion_gap_seconds":0.12345678901234567,"phases":[],"live_prefix":{},"live_prefix_recovery":{}}),
    )?;
    write(&case.join("physical-recovery.json"), &json!({"copies":3}))?;
    Ok(case)
}
#[test]
fn failed_assisted_and_native_history_values_are_preserved() -> Result<()> {
    let root = fixture()?;
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        fs::write(root.path().join(OsStr::from_bytes(b"ignored-\xff")), b"")?;
    }
    let case = passing_case(root.path())?;
    write(&case.join("manual-recovery-assist.json"), &json!({}))?;
    write(&case.join("multipart-summary.json"), &json!({"lost":0}))?;
    write(
        &root.path().join("fault-a/status.json"),
        &json!({"passed":false}),
    )?;
    let report = summarize(root.path())?;
    assert_eq!(report["fixture"], "fixture-original");
    assert_eq!(
        report["cases"][0],
        json!({"case":"fault-a","passed":false,"external_assist":false})
    );
    assert_eq!(report["cases"][1]["external_assist"], true);
    assert_eq!(report["cases"][1]["automatic_metadata_sweeps"], 0);
    assert_eq!(report["cases"][1]["multipart"], json!({"lost":0}));
    assert_eq!(
        report["native_final"]["integer"],
        json!(9007199254740993_u64)
    );
    assert_eq!(report["cumulative_ack_objects"], 1);
    assert_eq!(report["cumulative_attempted_objects"], 2);
    assert_eq!(report["optional_attempts_present"], 1);
    Ok(())
}
#[test]
fn absent_empty_valid_and_truncated_sweep_journals_are_distinct() -> Result<()> {
    let root = fixture()?;
    let case = passing_case(root.path())?;
    let journal = case.join("live-repair-prefix/metadata-sweeps.jsonl");
    assert_eq!(records_count(&journal)?, 0);
    fs::create_dir_all(journal.parent().unwrap())?;
    fs::write(&journal, b"")?;
    assert_eq!(records_count(&journal)?, 0);
    fs::write(&journal, b"{}\n{\"count\":2}\n")?;
    assert_eq!(
        summarize(root.path())?["cases"][0]["automatic_metadata_sweeps"],
        2
    );
    fs::write(&journal, b"{}\n{\"count\":2}")?;
    assert!(summarize(root.path()).is_err());
    fs::write(&journal, b"not-json\n")?;
    assert!(summarize(root.path()).is_err());
    Ok(())
}
#[test]
fn nanosecond_audit_ordering_is_not_rounded() -> Result<()> {
    let root = fixture()?;
    let time = root
        .path()
        .join("reconciliation.json")
        .metadata()?
        .modified()?;
    File::open(root.path().join("physical-recovery.json"))?
        .set_modified(time - Duration::from_nanos(1))?;
    assert!(
        summarize(root.path())
            .unwrap_err()
            .to_string()
            .contains("predates final")
    );
    File::open(root.path().join("physical-recovery.json"))?.set_modified(time)?;
    File::open(root.path().join("fault-history.json"))?
        .set_modified(time + Duration::from_nanos(1))?;
    assert!(
        summarize(root.path())
            .unwrap_err()
            .to_string()
            .contains("new history")
    );
    Ok(())
}
#[test]
fn stale_reconciliation_and_failed_native_proofs_cannot_publish() -> Result<()> {
    let root = fixture()?;
    let path = root.path().join("reconciliation.json");
    let mut value = read(&path)?;
    value["objects_verified"] = json!(1);
    write(&path, &value)?;
    assert!(
        summarize(root.path())
            .unwrap_err()
            .to_string()
            .contains("Stale reconciliation")
    );
    value["objects_verified"] = json!(3);
    value["corrupt_objects"] = json!(["wrong body"]);
    write(&path, &value)?;
    assert!(
        summarize(root.path())
            .unwrap_err()
            .to_string()
            .contains("Failed final")
    );
    let root = fixture()?;
    let path = root.path().join("physical-recovery.json");
    let mut value = read(&path)?;
    value["missing_native_replicas"] = json!(1);
    write(&path, &value)?;
    assert!(
        summarize(root.path())
            .unwrap_err()
            .to_string()
            .contains("native all-copy")
    );
    Ok(())
}
#[test]
fn retained_historical_report_matches_when_raw_evidence_is_available() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("results/production-20261116");
    let saved = root.join("saved-report.json");
    if !saved.is_file() {
        eprintln!("Historical Garage raw fixture unavailable; no historical replay claim");
        return Ok(());
    }
    assert_eq!(summarize(&root)?, read(&saved)?);
    Ok(())
}
