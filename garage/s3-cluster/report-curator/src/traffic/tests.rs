use super::*;
use std::os::unix::fs::symlink;

fn call(value: Value) -> Result<Value> {
    request(&serde_json::to_vec(&value)?)
}

#[test]
fn writer_order_keeps_unresolved_and_ambiguous_attempts_optional() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let first = root.join("fault-a");
    let second = root.join("fault-z");
    fs::create_dir(&second)?;
    fs::create_dir(&first)?;
    fs::write(
        first.join("churn.jsonl"),
        concat!(
            "{\"stage\":\"attempt\",\"object\":{\"key\":\"one\",\"size\":12}}\n",
            "{\"stage\":\"attempt\",\"object\":{\"key\":\"two\"}}\n",
            "{\"stage\":\"ack\",\"key\":\"one\"}\n",
        ),
    )?;
    fs::write(
        first.join("multipart.jsonl"),
        concat!(
            "{\"stage\":\"attempt\",\"object\":{\"key\":\"three\"}}\n",
            "{\"stage\":\"ambiguous\",\"key\":\"three\"}\n",
        ),
    )?;
    let last = second.join("churn.jsonl");
    fs::write(
        &last,
        "{\"stage\":\"attempt\",\"object\":{\"key\":\"four\"}}\n",
    )?;
    let value = json!({"mode": "history", "root": root});
    assert_eq!(
        call(value.clone())?,
        json!([
            {"object":{"key":"one","size":12},"acked":true},
            {"object":{"key":"two"},"acked":false},
            {"object":{"key":"three"},"acked":false},
            {"object":{"key":"four"},"acked":false},
        ])
    );
    fs::write(
        last,
        "{\"stage\":\"attempt\",\"object\":{\"key\":\"one\"}}\n",
    )?;
    assert!(
        call(value)
            .unwrap_err()
            .to_string()
            .contains("across histories")
    );
    Ok(())
}

#[test]
fn writer_rejects_duplicate_or_orphan_outcomes_and_partial_durable_frames() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let journal = tmp.path().canonicalize()?.join("churn.jsonl");
    const ATTEMPT: &str = "{\"stage\":\"attempt\",\"object\":{\"key\":\"1\"}}\n";
    const ACK: &str = "{\"stage\":\"ack\",\"key\":\"1\"}\n";
    let mode = json!({"mode": "attempts", "path": journal});
    for raw in [
        ACK.to_owned(),
        ATTEMPT.repeat(2),
        format!("{ATTEMPT}{ACK}{ACK}"),
        ATTEMPT.trim_end().to_owned(),
        "{\"stage\":\"attempt\",\"object\":{\"key\":\"1\",\"key\":\"2\"}}\n".to_owned(),
        "{\"stage\":\"attempt\",\"stage\":\"ack\",\"key\":\"1\"}\n".to_owned(),
    ] {
        fs::write(&journal, &raw)?;
        assert!(call(mode.clone()).is_err(), "{raw}");
    }
    fs::write(&journal, format!("{ATTEMPT}{ACK}"))?;
    assert!(call(json!({"mode":"prefix","path":journal})).is_err());
    let mut raw = String::new();
    for i in 0..5 {
        raw.push_str(&format!("{ATTEMPT}{ACK}").replace("\"1\"", &format!("\"{i}\"")));
    }
    fs::write(&journal, raw)?;
    assert_eq!(call(json!({"mode":"prefix","path":journal}))?, 5);
    Ok(())
}

#[test]
fn completed_fault_keeps_its_durable_ack_and_ambiguous_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let case = root.join("fault-completed");
    fs::create_dir(&case)?;
    fs::write(case.join("status.json"), r#"{"passed":true}"#)?;
    let mode = json!({"mode": "history", "root": root});
    assert!(call(mode.clone()).is_err(), "missing result");
    fs::write(
        case.join("result.json"),
        r#"{"writer":{"ack":1,"ambiguous":1}}"#,
    )?;
    let journal = case.join("churn.jsonl");
    assert!(call(mode.clone()).is_err(), "missing journal");
    let data = concat!(
        "{\"stage\":\"attempt\",\"object\":{\"key\":\"a\"}}\n",
        "{\"stage\":\"ack\",\"key\":\"a\"}\n",
        "{\"stage\":\"attempt\",\"object\":{\"key\":\"b\"}}\n",
    );
    fs::write(&journal, data)?;
    assert!(
        call(mode.clone()).is_err(),
        "unresolved cannot become ambiguous"
    );
    fs::write(
        &journal,
        format!("{data}{{\"stage\":\"ambiguous\",\"key\":\"b\"}}\n"),
    )?;
    assert_eq!(call(mode)?.as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
fn live_progress_ignores_only_the_incomplete_final_frame() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let case = tmp.path().canonicalize()?;
    let mode = json!({"mode": "progress", "case": case, "since": 2});
    assert_eq!(call(mode.clone())?, json!([0, 0]));
    fs::write(
        case.join("churn.jsonl"),
        concat!(
            "{\"stage\":\"attempt\",\"object\":{\"key\":\"a\"}}\n",
            "{\"stage\":\"ack\",\"key\":\"a\",\"time\":1}\n",
            "{\"stage\":\"attempt\",\"object\":{\"key\":\"b\"}}\n",
            "{\"stage\":\"ack\",\"key\":\"b\",\"time\":2}\n",
            "{\"stage\":\"ack\",\"key\":\"b\",\"time\":3}",
        ),
    )?;
    let reader = case.join("reader.jsonl");
    fs::write(
        &reader,
        b"{\"stage\":\"get\",\"time\":3}\n{\"stage\":\"get\",\"data\":\"\xf0",
    )?;
    assert_eq!(call(mode.clone())?, json!([1, 1]));
    let journal = case.join("churn.jsonl");
    let original = fs::read(&journal)?;
    fs::write(&journal, [original.as_slice(), b"\n"].concat())?;
    assert!(call(mode.clone()).is_err(), "complete duplicate ACK");
    fs::write(&journal, original)?;
    fs::write(&reader, "{bad}\n")?;
    assert!(call(mode.clone()).is_err());
    fs::remove_file(&reader)?;
    symlink(case.join("nonexistent"), reader)?;
    assert!(call(mode).is_err());
    Ok(())
}

#[test]
fn report_preserves_phase_boundaries_and_rejects_corrupted_chronology() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let case = tmp.path().canonicalize()?.join("fault-report");
    fs::create_dir(&case)?;
    let marks = case.join("phases.jsonl");
    fs::write(
        &marks,
        concat!(
            "{\"phase\":\"baseline\",\"time\":1}\n",
            "{\"phase\":\"fault\",\"time\":2}\n",
            "{\"phase\":\"done\",\"time\":3}\n",
        ),
    )?;
    fs::write(
        case.join("reader.jsonl"),
        concat!(
            "{\"stage\":\"get\",\"time\":1.5,\"seconds\":0.002}\n",
            "{\"stage\":\"get_error\",\"time\":2,\"seconds\":0.008}\n",
            "{\"stage\":\"get\",\"time\":2.5,\"seconds\":0.003}\n",
            "{\"stage\":\"wrong\",\"time\":2.6}\n",
        ),
    )?;
    let mode = json!({"mode": "report", "case": case});
    let result = call(mode.clone())?;
    let report = &result["report"];
    assert_eq!(report["reader"], json!({"get":2,"get_error":1,"wrong":1}));
    assert_eq!(report["longest_read_completion_gap_seconds"], 1.0);
    assert_eq!(report["phases"]["baseline"]["get_error"]["count"], 0);
    assert_eq!(report["phases"]["fault"]["get_error"]["p99_ms"], 8.0);
    assert_eq!(report["phases"]["fault"]["get"]["ops_per_second"], 1.0);
    assert_eq!(result["history"], json!([]));
    fs::write(
        marks,
        "{\"phase\":\"first\",\"time\":4}\n{\"phase\":\"second\",\"time\":3}\n",
    )?;
    assert!(call(mode).is_err());
    Ok(())
}

fn prefix_rows(count: usize) -> Vec<u8> {
    let mut raw = Vec::new();
    for key in 0..count {
        writeln!(
            raw,
            "{{\"stage\":\"attempt\",\"object\":{{\"key\":\"{key}\"}}}} "
        )
        .unwrap();
        writeln!(raw, "{{\"stage\":\"ack\",\"key\":\"{key}\"}}").unwrap();
    }
    raw
}

#[test]
fn capture_prefix_keeps_exact_complete_rows_and_durable_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let source = root.join("source.jsonl");
    let output = root.join("prefix");
    fs::create_dir(&output)?;
    let mut complete = prefix_rows(5);
    complete.extend_from_slice(b"{\"stage\":\"attempt\",\"object\":{\"key\":\"ambiguous\"}}\n{\"stage\":\"ambiguous\",\"key\":\"ambiguous\"}\n");
    let mut raw = complete.clone();
    raw.extend_from_slice(b"{\"stage\":\"attempt\"");
    fs::write(&source, &raw)?;
    let request =
        json!({"mode":"capture-prefix","source":source,"output":output,"captured_at":123.25});
    assert_eq!(
        call(request.clone())?,
        json!({"ack_objects":5,"captured_at":123.25})
    );
    assert_eq!(fs::read(output.join("churn.jsonl"))?, complete);
    assert_eq!(fs::read(&source)?, raw);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(output.join("prefix.json"))?)?,
        json!({"ack_objects":5,"captured_at":123.25})
    );
    assert!(!output.join("prefix.tmp").exists());
    assert!(call(request).is_err());
    Ok(())
}

#[test]
fn capture_prefix_failure_retains_raw_without_success_or_overwrite() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let source = root.join("source.jsonl");
    for (name, raw) in [
        ("short", prefix_rows(4)),
        ("duplicate", [prefix_rows(5), prefix_rows(1)].concat()),
        ("invalid", b"not-json\n".to_vec()),
    ] {
        let output = root.join(name);
        fs::create_dir(&output)?;
        fs::write(&source, &raw)?;
        assert!(call(json!({"mode":"capture-prefix","source":source,"output":output})).is_err());
        assert_eq!(fs::read(output.join("churn.jsonl"))?, raw);
        assert!(!output.join("prefix.json").exists());
    }
    let output = root.join("existing");
    fs::create_dir(&output)?;
    fs::write(output.join("prefix.json"), "failed evidence")?;
    assert!(capture_prefix(&source, &output, None).is_err());
    assert_eq!(
        fs::read_to_string(output.join("prefix.json"))?,
        "failed evidence"
    );
    assert!(!output.join("churn.jsonl").exists());
    Ok(())
}

#[test]
fn capture_prefix_rejects_linked_and_noncanonical_paths_before_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let source = root.join("source.jsonl");
    fs::write(&source, prefix_rows(5))?;
    let output = root.join("output");
    fs::create_dir(&output)?;
    let alias = root.join("alias");
    symlink(&output, &alias)?;
    for path in [
        alias.clone(),
        alias.join("."),
        alias.join("..").join("output"),
    ] {
        assert!(capture_prefix(&source, &path, None).is_err());
    }
    let source_alias = root.join("source-alias");
    symlink(&source, &source_alias)?;
    assert!(capture_prefix(&source_alias, &output, None).is_err());
    for timestamp in [-1.0, f64::NAN, f64::INFINITY] {
        assert!(capture_prefix(&source, &output, Some(timestamp)).is_err());
    }
    assert!(!output.join("churn.jsonl").exists());
    Ok(())
}
