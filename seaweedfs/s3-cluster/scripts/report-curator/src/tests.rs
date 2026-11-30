use super::*;
use std::time::{Duration, SystemTime};

fn save(root: &Path, name: &str, receipt: Value) -> io::Result<()> {
    fs::write(root.join(name), receipt.to_string())
}

fn body(objects: usize) -> Value {
    json!({"objects_verified":objects,"missing_acknowledged_keys":0,"corrupt_objects":0,"stale_versions":0,"extra_or_duplicate_keys":0})
}

fn physical(objects: usize, mismatches: usize) -> Value {
    json!({"objects":objects,"direct_replica_chunk_reads":15,"mismatched_objects":mismatches,"non_owner_negative_control":true})
}

fn mark_file(root: &Path, name: &str, nanos: u32) -> io::Result<()> {
    File::open(root.join(name))?
        .set_modified(SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, nanos))
}

#[test]
fn failed_multipart_publication_remains_visible_without_creating_an_ack() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let case = root.join("fault-multipart-original");
    fs::create_dir(&case)?;
    save(&case, "status.json", json!({"passed":false}))?;
    save(
        &case,
        "multipart-published.json",
        json!([{"key":"seed"},{"key":"only-native"}]),
    )?;
    save(root, "manifest.json", json!([{"key":"seed"}]))?;
    save(root, "cases-manifest.json", json!([{"key":"seed"}]))?;
    save(
        root,
        "fault-history.json",
        json!([
            {"object":{"key":"client-ack"},"acked":true},
            {"object":{"key":"other-attempt"},"acked":false}
        ]),
    )?;
    save(root, "fixture.json", json!({"id":"fixture"}))?;
    save(root, "reconciliation.json", body(4))?;
    save(root, "replica-byte-audit.json", physical(3, 0))?;
    for (name, ns) in [
        ("manifest.json", 100),
        ("cases-manifest.json", 100),
        ("fault-history.json", 100),
        ("fault-multipart-original/multipart-published.json", 150),
        ("reconciliation.json", 200),
        ("replica-byte-audit.json", 300),
    ] {
        mark_file(root, name, ns)?;
    }
    let report = summarize(root)?;
    assert_eq!(
        report["failed_cases_preserved"],
        json!(["fault-multipart-original"])
    );
    assert_eq!(report["passed_cases"], 0);
    assert_eq!(report["cumulative_ack_objects"], 1);
    assert_eq!(report["optional_attempts_present"], 2);
    assert_eq!(report["observed_publications_without_client_ack"], 1);

    fs::write(case.join("multipart.jsonl"), b"{}\n")?;
    mark_file(&case, "multipart.jsonl", 101)?;
    assert!(
        summarize(root)
            .unwrap_err()
            .to_string()
            .contains("Fault history predates")
    );
    mark_file(&case, "multipart.jsonl", 100)?;
    mark_file(root, "cases-manifest.json", 201)?;
    assert!(
        summarize(root)
            .unwrap_err()
            .to_string()
            .contains("Final verification is stale")
    );
    mark_file(root, "cases-manifest.json", 100)?;
    save(root, "replica-byte-audit.json", physical(3, 1))?;
    assert!(
        summarize(root)
            .unwrap_err()
            .to_string()
            .contains("physical-byte oracle")
    );
    Ok(())
}

#[test]
fn fault_report_replays_nanosecond_clock_and_durable_events() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let stopped = |exit_code, oom| json!({"State":{"Running":false,"ExitCode":exit_code,"OOMKilled":oom,"FinishedAt":"1970-01-01T00:00:02.123456987Z"}});
    save(root, "stopped.json", stopped(137, false))?;
    fs::write(
        root.join("phases.jsonl"),
        concat!(
            "{\"phase\":\"injection\",\"time\":2}\n",
            "{\"phase\":\"outage\",\"time\":2.2}\n",
            "{\"phase\":\"repair\",\"time\":4}\n",
            "{\"phase\":\"after\",\"time\":5}\n"
        ),
    )?;
    let writes = root.join("churn.jsonl");
    let journal = concat!(
        "{\"stage\":\"ack\",\"time\":1}\n",
        "{\"stage\":\"ack\",\"time\":3.123456}\n",
        "{\"stage\":\"ack\",\"time\":4}\n",
        "{\"stage\":\"ambiguous\"}\n"
    );
    fs::write(&writes, journal)?;
    fs::write(
        root.join("reader.jsonl"),
        concat!(
            "{\"stage\":\"get\",\"time\":3}\n",
            "{\"stage\":\"get\",\"time\":4}\n",
            "{\"stage\":\"get_error\"}\n"
        ),
    )?;
    save(root, "reconciliation.json", body(3))?;
    save(root, "replica-byte-audit.json", physical(3, 0))?;
    save(
        root,
        "result.json",
        json!({"mode":"process","target":"volume0","longest_read_completion_gap_seconds":1,
        "ready_seconds":2,"survivors_unchanged":true,"phases":{}}),
    )?;
    let report = fault::summarize(root, "fault-example")?;
    assert_eq!(report["first_ack_after_proven_exit_seconds"], 1.0);
    assert_eq!(report["ack_objects"], 3);
    assert_eq!(report["outage_ack_objects"], 1);
    assert_eq!(report["outage_gets"], 1);
    assert_eq!(report["get_errors"], 1);

    fs::remove_file(root.join("reader.jsonl"))?;
    assert!(
        fault::summarize(root, "fault-example")
            .unwrap_err()
            .to_string()
            .contains("lacks a successful read witness")
    );
    fs::write(root.join("reader.jsonl"), "{\"stage\":\"wrong\"}\n")?;
    assert!(
        fault::summarize(root, "fault-example")
            .unwrap_err()
            .to_string()
            .contains("Reader recorded incorrect data")
    );
    fs::write(&writes, journal.trim_end())?;
    assert!(
        fault::summarize(root, "fault-example")
            .unwrap_err()
            .to_string()
            .contains("Incomplete durable journal")
    );
    fs::write(&writes, "{\"stage\":\"ack\",\"time\":2}\n")?;
    assert!(
        fault::summarize(root, "fault-example")
            .unwrap_err()
            .to_string()
            .contains("No successful write")
    );
    for (exit_code, oom) in [(0, false), (137, true)] {
        save(root, "stopped.json", stopped(exit_code, oom))?;
        assert!(
            fault::summarize(root, "fault-example")
                .unwrap_err()
                .to_string()
                .contains("SIGKILL")
        );
    }
    Ok(())
}
