use super::{cells, digest, resources, stamp, summary};
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn inclusive_quartiles_preserve_short_trial_distributions() {
    assert_eq!(summary(Vec::new()), json!({"samples": 0}));
    let stats = summary(vec![12.0, 2.0, 6.0]);
    assert_eq!(stats["median"], 6.0);
    assert_eq!(stats["min"], 2.0);
    assert_eq!(stats["max"], 12.0);
    assert_eq!(stats["iqr"], 5.0);
}

#[test]
fn journal_counts_only_requests_inside_the_measured_window() {
    let body = br#"{"event":"response","started_at":"2026-11-21T00:00:00.9Z","ended_at":"2026-11-21T00:00:01.1Z"}
{"event":"response","started_at":"2026-11-21T00:00:01Z","ended_at":"2026-11-21T00:00:02Z","outcome":"accepted","first":1000,"last_exclusive":2000,"raw_bytes":40000,"wire_bytes":1000,"http_ms":2.5,"encoding_ms":1.5}
{"event":"response","started_at":"2026-11-21T00:00:01.2Z","ended_at":"2026-11-21T00:00:01.9Z","outcome":"transport_error","raw_bytes":20000,"wire_bytes":1000,"http_ms":9.5,"encoding_ms":1.2}
{"event":"response","started_at":"2026-11-21T00:00:01.9Z","ended_at":"2026-11-21T00:00:02.1Z"}"#;
    let start = stamp("2026-11-21T00:00:01Z").unwrap();
    let end = stamp("2026-11-21T00:00:02Z").unwrap();
    let report = cells::journal(Path::new("requests.jsonl"), body, Some((start, end))).unwrap();
    assert_eq!(report["response_count"], 2);
    assert_eq!(report["unacknowledged_responses"], 1);
    assert_eq!(report["accepted_records"], 1000);
    assert_eq!(report["accepted_records_per_second"], 1000.0);
    assert_eq!(report["wire_ratio"], 30.0);
    assert_eq!(report["http_request_ms"]["p999"], 9.5);
    assert_eq!(report["history_sha256"], digest(body));
}

#[test]
fn resource_slice_replay_preserves_existing_evidence() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("slice.jsonl");
    let original = b"{\"type\": \"environment\"}\n";
    fs::write(&path, original).unwrap();
    resources::preserve_slice(&path, &[json!({"type": "environment"})]).unwrap();
    assert!(resources::preserve_slice(&path, &[json!({"type": "sample"})]).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);

    let link = temporary.path().join("foreign.jsonl");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(resources::preserve_slice(&link, &[json!({"type": "environment"})]).is_err());
}

#[test]
fn unrelated_resource_stream_is_selected_by_its_header_only() {
    let temporary = tempfile::tempdir().unwrap();
    let stream = temporary.path().join("resources-crash.jsonl");
    fs::write(&stream, b"{\"command\":[\"metrics-fault-case\"]}\n").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&stream)
        .unwrap()
        .set_len(super::LIMIT + 1)
        .unwrap();
    assert!(
        resources::windows(temporary.path(), temporary.path(), "unused", &mut [])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn fixture_and_case_directory_bind_the_run() {
    let temporary = tempfile::tempdir().unwrap();
    let case = temporary.path().join("run-a");
    fs::create_dir(&case).unwrap();
    fs::write(case.join("fixture.json"), b"{\"run\":\"run-a\"}").unwrap();
    assert!(super::fixture(&case, &json!({"run":"run-a"})).is_ok());
    assert!(super::fixture(&case, &json!({"run":"run-b"})).is_err());
}
