use super::*;
use std::time::{Duration, SystemTime};

fn saved(root: &Path, name: &str, value: Value) -> io::Result<()> {
    fs::write(root.join(name), value.to_string())
}

#[test]
fn manifests_and_ack_keys_are_unioned_without_promoting_ambiguous_writes() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    saved(root, "manifest.json", json!([{"key":"seed"}]))?;
    saved(root, "cases-manifest.json", json!([{"key":"seed"}]))?;
    saved(
        root,
        "benchmark-manifest.json",
        json!([{"key":"benchmark"}]),
    )?;
    saved(
        root,
        "fault-history.json",
        json!([
            {"acked":true,"object":{"key":"new"}},
            {"acked":false,"object":{"key":"ambiguous"}}
        ]),
    )?;
    assert_eq!(witness(root)?, (3, 2, 1));
    Ok(())
}

#[test]
fn freshness_keeps_nanosecond_witness_and_physical_ordering() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let set = |name: &str, ns| {
        let stamp = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, ns);
        File::create(root.join(name))?.set_modified(stamp)
    };
    for (name, ns) in [
        ("fault-history.json", 100),
        ("benchmark-attempts.json", 100),
        ("heal-status.json", 150),
        ("reconciliation.json", 200),
        ("native-health.json", 200),
        ("physical-baseline.json", 180),
        ("physical-recovery.json", 200),
    ] {
        set(name, ns)?;
    }
    freshness(root)?;
    set("benchmark-attempts.json", 201)?;
    assert!(
        freshness(root)
            .unwrap_err()
            .to_string()
            .contains("Body readback predates")
    );
    set("benchmark-attempts.json", 100)?;
    set("physical-recovery.json", 199)?;
    assert!(
        freshness(root)
            .unwrap_err()
            .to_string()
            .contains("predates full body readback")
    );
    set("physical-recovery.json", 200)?;
    set("physical-baseline.json", 201)?;
    assert!(
        freshness(root)
            .unwrap_err()
            .to_string()
            .contains("predates its fingerprint baseline")
    );
    Ok(())
}

#[test]
fn physical_receipt_binds_to_native_deployment_and_counts_all_golden_files() -> io::Result<()> {
    let identity = json!({"deployment":"deployment"});
    let baseline = json!({"deployment":"deployment","parts":{
        "object-a":{"rustfs0":{"chunk":"hash"},"rustfs1":{}},
        "object-b":{"rustfs2":{"part-1":"hash","part-2":"hash"}}
    }});
    let physical = json!({"native_deployment":"deployment","objects":3,"physical_metadata_copies":12,
        "missing_metadata_copies":0,"changed_payload_fingerprints":0,"retained_immutable_payload_files":3});
    validate_physical(&physical, &baseline, 3, &identity)?;
    for (key, value, message) in [
        (
            "native_deployment",
            json!("foreign"),
            "another native deployment",
        ),
        (
            "physical_metadata_copies",
            json!(11),
            "native physical evidence",
        ),
        (
            "changed_payload_fingerprints",
            json!(1),
            "native physical evidence",
        ),
        (
            "retained_immutable_payload_files",
            json!(2),
            "retained golden files",
        ),
    ] {
        let mut changed = physical.clone();
        changed[key] = value;
        let error = validate_physical(&changed, &baseline, 3, &identity).unwrap_err();
        assert!(error.to_string().contains(message), "{key}: {error}");
    }
    Ok(())
}

#[test]
fn failed_case_does_not_need_result_and_unfinished_case_is_refused() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    fs::create_dir(root.join("fault-case"))?;
    saved(
        root,
        "fault-case/status.json",
        json!({"passed":false,"reason":"real failure"}),
    )?;
    assert_eq!(
        saved_cases(root)?,
        vec![json!({"case":"fault-case","passed":false,"reason":"real failure"})]
    );
    saved(
        root,
        "fault-case/status.json",
        json!({"passed":false,"reason":"case not completed"}),
    )?;
    assert!(
        saved_cases(root)
            .unwrap_err()
            .to_string()
            .contains("has not completed")
    );
    Ok(())
}

#[test]
fn isolated_native_helper_keeps_the_required_coverage_floor() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    saved(root, "native-health.json", json!({}))?;
    saved(
        root,
        "heal-status.json",
        json!({"outcome":{
            "execution":{"state":"completed"},"coverage":"complete",
            "counters":{"processed":1,"healed":0,"unchanged":1,"failed":0,"skipped":0,"unknown":0,"overflowed":false}
        }}),
    )?;
    assert!(
        native_proof(root, 2)
            .unwrap_err()
            .to_string()
            .contains("fixed ACK prefix")
    );
    assert!(
        native_proof(root, 1)
            .unwrap_err()
            .to_string()
            .contains("missing native member observation")
    );
    Ok(())
}
