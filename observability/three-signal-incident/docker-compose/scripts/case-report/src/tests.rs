use super::*;
use std::os::unix::fs::symlink;

const CASE: &str = "0123456789abcdef0123456789abcdef";

fn setup(root: &Path) -> io::Result<std::path::PathBuf> {
    let case = root.join("results/cases").join(CASE);
    let grafana = case.join("grafana");
    fs::create_dir_all(grafana.join("logs"))?;
    fs::write(case.join("case.json"), b"{\"phase\":\"failed-restart\"}")?;
    fs::write(case.join("fixture.json"), b"{\"owned\":true}")?;
    fs::write(grafana.join("fenced.json"), b"{\"owned\":true}")?;
    Ok(grafana)
}

#[test]
fn summarizes_fenced_evidence_including_failed_readback() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let grafana = setup(fixture.path())?;
    fs::write(
        grafana.join("logs/requests.jsonl"),
        concat!(
            "{\"event\":\"intent\"}\n",
            "{\"event\":\"response\",\"raw_bytes\":100,\"wire_bytes\":20,\"outcome\":\"error\"}\n",
            "{\"event\":\"response\",\"raw_bytes\":50,\"wire_bytes\":5,\"outcome\":\"ack\",\"http_ms\":3.5}\n",
        ),
    )?;
    fs::create_dir(grafana.join("reader"))?;
    fs::write(
        grafana.join("reader/reads.jsonl"),
        concat!(
            "{\"signal\":\"logs\",\"kind\":\"recent\",\"result\":\"fidelity-mismatch\",\"sampled_ack_age_ms\":17}\n",
            "{\"signal\":\"logs\",\"kind\":\"old\",\"result\":\"missing\"}\n",
        ),
    )?;
    fs::write(
        grafana.join("logs/readback-1.json"),
        b"{\"passed\":false,\"missing\":1}",
    )?;
    let report = summarize(fixture.path(), CASE)?;
    let observations = &report["backends"]["grafana"];
    assert_eq!(report["backends"].as_object().unwrap().len(), 1);
    assert_eq!(
        observations["signals"]["metrics"]["wire_compression_ratio"],
        Value::Null
    );
    assert_eq!(observations["signals"]["logs"]["requests"], 2);
    assert_eq!(
        observations["signals"]["logs"]["wire_compression_ratio"],
        6.0
    );
    assert_eq!(
        observations["signals"]["logs"]["request_http_latency_ms"]["p99_9"],
        3.5
    );
    assert_eq!(
        observations["live_read_outcomes"]["logs:recent:fidelity-mismatch"],
        1
    );
    assert_eq!(
        observations["visible_recent_ack_age_ms"]["logs"]["min"],
        17.0
    );
    assert_eq!(
        observations["frozen_readbacks"][0]["report"]["passed"],
        false
    );
    Ok(())
}

#[test]
fn rejects_invalid_case_linked_evidence_and_malformed_response() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let grafana = setup(fixture.path())?;
    assert!(summarize(fixture.path(), "../another-case").is_err());
    let requests = grafana.join("logs/requests.jsonl");
    let external = fixture.path().join("outside.jsonl");
    fs::write(&external, b"{\"event\":\"prepare\"}\n")?;
    symlink(&external, &requests)?;
    assert!(summarize(fixture.path(), CASE).is_err());
    fs::remove_file(&requests)?;
    fs::write(&requests, b"{\"event\":\"response\",\"raw_bytes\":0}\n")?;
    assert!(summarize(fixture.path(), CASE).is_err());
    File::create(&requests)?.set_len((INPUT_LIMIT + 1) as u64)?;
    assert!(
        summarize(fixture.path(), CASE)
            .unwrap_err()
            .to_string()
            .contains("Oversized")
    );
    Ok(())
}

#[test]
fn verifies_declared_frozen_journals_before_reporting() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let grafana = setup(fixture.path())?;
    let history =
        b"{\"event\":\"response\",\"raw_bytes\":10,\"wire_bytes\":5,\"outcome\":\"ack\"}\n";
    let mut hashes = BTreeMap::new();
    for signal in SIGNALS {
        fs::create_dir_all(grafana.join(signal))?;
        fs::write(grafana.join(signal).join("requests.jsonl"), history)?;
        hashes.insert(signal, format!("{:x}", Sha256::digest(history)));
    }
    let fence = grafana.join("fenced.json");
    fs::write(
        &fence,
        json!({"actors_stopped":true,"histories":hashes}).to_string(),
    )?;
    assert_eq!(
        summarize(fixture.path(), CASE)?["backends"]["grafana"]["signals"]["logs"]["requests"],
        1
    );
    let log = grafana.join("logs/requests.jsonl");
    let changed = std::str::from_utf8(history).unwrap().replace("10", "11");
    fs::write(&log, changed)?;
    assert!(
        summarize(fixture.path(), CASE)
            .unwrap_err()
            .to_string()
            .contains("SHA256 mismatch")
    );
    fs::remove_file(&log)?;
    assert!(
        summarize(fixture.path(), CASE)
            .unwrap_err()
            .to_string()
            .contains("Missing fenced history")
    );

    hashes.remove("logs");
    fs::write(
        &fence,
        json!({"actors_stopped":true,"histories":hashes}).to_string(),
    )?;
    assert!(summarize(fixture.path(), CASE).is_err());
    for diagnostic in [
        json!({"actors_stopped":false,"histories":hashes}),
        json!({"actors_stopped":true}),
    ] {
        fs::write(&fence, diagnostic.to_string())?;
        assert_eq!(
            summarize(fixture.path(), CASE)?["backends"]["grafana"]["signals"]["logs"]["requests"],
            0
        );
    }
    Ok(())
}

#[test]
fn rejects_linked_readback_directory() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let grafana = setup(fixture.path())?;
    let external = fixture.path().join("external");
    fs::create_dir(&external)?;
    fs::write(
        external.join("readback-failure.json"),
        b"{\"passed\":false}",
    )?;
    symlink(&external, grafana.join("partial-reconciliation"))?;
    assert!(
        summarize(fixture.path(), CASE)
            .unwrap_err()
            .to_string()
            .contains("Linked backend evidence")
    );
    Ok(())
}
