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
fn native_receipt_keeps_the_required_coverage_floor() -> io::Result<()> {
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

fn prefix_records(acknowledgements: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for index in 0..acknowledgements {
        for event in [
            json!({"stage":"attempt","object":{"key":format!("object-{index}")}}),
            json!({"stage":"ack","key":format!("object-{index}")}),
        ] {
            bytes.extend(serde_json::to_vec(&event).unwrap());
            bytes.push(b'\n');
        }
    }
    bytes
}

#[test]
fn fixed_prefix_keeps_exact_complete_bytes_and_ambiguous_tail() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let source = root.join("source.jsonl");
    let output = root.join("prefix");
    fs::create_dir(&output)?;
    let mut complete = prefix_records(5);
    complete.extend_from_slice(b"{\"stage\":\"attempt\",\"object\":{\"key\":\"ambiguous\"}}\n{\"stage\":\"ambiguous\",\"key\":\"ambiguous\"}\n");
    let mut live = complete.clone();
    live.extend_from_slice(b"{\"stage\":\"ack\",\"key\":\"partial");
    fs::write(&source, &live)?;
    let expected = json!({"ack_objects":5,"captured_at":123.125});
    assert_eq!(
        traffic::prefix(&source, &output, &json!({"captured_at":123.125}))?,
        expected
    );
    assert_eq!(fs::read(output.join("churn.jsonl"))?, complete);
    assert_eq!(read(&output.join("prefix.json"))?, expected);
    assert_eq!(fs::read(&source)?, live);
    assert!(!output.join("prefix.tmp").exists());
    assert!(traffic::prefix(&source, &output, &json!({})).is_err());
    assert_eq!(read(&output.join("prefix.json"))?, expected);
    Ok(())
}

#[test]
fn prefix_rejects_bad_outcomes_and_fewer_than_five_acks_without_publication() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let source = root.join("source.jsonl");
    let output = root.join("prefix");
    fs::create_dir(&output)?;
    let mut duplicate = prefix_records(5);
    duplicate.extend_from_slice(b"{\"stage\":\"ack\",\"key\":\"object-0\"}\n");
    for bytes in [prefix_records(4), duplicate] {
        fs::write(&source, bytes)?;
        assert!(traffic::prefix(&source, &output, &json!({})).is_err());
        assert!(fs::read_dir(&output)?.next().is_none());
    }
    let mut ambiguous = prefix_records(4);
    ambiguous.extend_from_slice(b"{\"stage\":\"attempt\",\"object\":{\"key\":\"unknown\"}}\n{\"stage\":\"ambiguous\",\"key\":\"unknown\"}\n");
    fs::write(&source, ambiguous)?;
    assert!(traffic::prefix(&source, &output, &json!({})).is_err());
    assert!(fs::read_dir(&output)?.next().is_none());
    Ok(())
}

#[test]
fn prefix_preserves_existing_partial_publication_and_requires_real_paths() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let source = root.join("source.jsonl");
    let output = root.join("prefix");
    fs::write(&source, prefix_records(5))?;
    fs::create_dir(&output)?;
    fs::write(output.join("prefix.json"), "original failed receipt")?;
    assert!(traffic::prefix(&source, &output, &json!({})).is_err());
    assert_eq!(
        fs::read_to_string(output.join("prefix.json"))?,
        "original failed receipt"
    );
    assert!(!output.join("churn.jsonl").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&output, root.join("alias"))?;
        assert!(traffic::prefix(&source, &root.join("alias"), &json!({})).is_err());
        assert!(traffic::prefix(&source, &root.join("alias/../prefix"), &json!({})).is_err());
        let empty = root.join("empty-output");
        fs::create_dir(&empty)?;
        std::os::unix::fs::symlink(&empty, root.join("empty-alias"))?;
        assert!(traffic::prefix(&source, &root.join("empty-alias/."), &json!({})).is_err());
        assert!(fs::read_dir(&empty)?.next().is_none());
    }
    Ok(())
}

#[test]
fn prefix_size_and_historical_timestamp_bounds_fail_before_publication() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let source = root.join("source.jsonl");
    let output = root.join("prefix");
    fs::create_dir(&output)?;
    fs::write(&source, prefix_records(5))?;
    for timestamp in [Value::Null, json!(false), json!(-1), json!("bad")] {
        assert!(traffic::prefix(&source, &output, &json!({"captured_at":timestamp})).is_err());
        assert!(fs::read_dir(&output)?.next().is_none());
    }
    File::create(&source)?.set_len(64 * 1024 * 1024 + 1)?;
    assert!(
        traffic::prefix(&source, &output, &json!({}))
            .unwrap_err()
            .to_string()
            .contains("64 MiB")
    );
    assert!(fs::read_dir(&output)?.next().is_none());
    Ok(())
}
