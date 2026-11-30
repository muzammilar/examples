use super::{journal, resource_path, sha256, stamp};
use serde_json::{Map, json};
use std::{fs, path::Path};

#[test]
fn sparse_missing_ids_keep_their_exact_ranges() {
    let ids: Vec<_> = (4..105).chain([200, 201, 203]).collect();
    let mut counts = Map::from_iter([("missing".into(), json!(ids))]);
    journal::compact_ids(&mut counts, "missing").unwrap();
    assert_eq!(counts["missing_count"], 104);
    assert_eq!(
        counts["missing_ranges_start_inclusive_end_exclusive"],
        json!([[4, 105], [200, 202], [203, 204]])
    );
    assert!(!counts.contains_key("missing"));

    let mut malformed = Map::from_iter([("unexpected".into(), json!([-1]))]);
    assert!(journal::compact_ids(&mut malformed, "unexpected").is_err());
}

#[test]
fn reader_groups_retain_failed_and_successful_rows() {
    let raw = br#"{"signal":"logs","kind":"recent","result":"visible","query_ms":0.21}
{"signal":"logs","kind":"recent","result":"visible","query_ms":0.33}
{"signal":"logs","kind":"recent","result":"missing","query_ms":1.4}"#;
    let path = Path::new("reads.jsonl");
    let result = journal::reader(path, raw).unwrap();
    assert_eq!(
        result["counts"],
        json!({"logs:recent:visible":2,"logs:recent:missing":1})
    );
    assert_eq!(result["query_ms"]["logs:recent:visible"]["p95"], 0.33);
    assert_eq!(result["history_sha256"], sha256(raw));
    assert!(
        journal::reader(
            path,
            br#"{"signal":"logs","kind":"recent","result":"missing"}"#
        )
        .is_err()
    );
}

#[test]
fn resource_header_and_window_bind_the_capture_to_a_case() {
    let raw = br#"{"type":"environment","run_id":12,"command":["make","failover-collector-case"]}
{"utc":"2026-11-28T00:00:00.100000Z"}
{"utc":"2026-11-28T00:00:00.700000Z"}
"#;
    let path = resource_path("results/resources-12.jsonl").unwrap();
    let at = |time| stamp(time).unwrap();
    let window = Some((
        at("2026-11-28T00:00:00.100000001Z"),
        at("2026-11-28T00:00:00.600000Z"),
    ));
    assert!(journal::check_resource_window(path, raw, "failover-collector", window).is_ok());
    assert!(journal::check_resource_window(path, raw, "failover-app", window).is_err());
    assert!(
        journal::check_resource_window(
            Path::new("results/resources-11.jsonl"),
            raw,
            "failover-collector",
            window
        )
        .is_err()
    );
    let late = Some((
        at("2026-11-28T00:00:00.600000Z"),
        at("2026-11-28T00:00:00.700000001Z"),
    ));
    assert!(journal::check_resource_window(path, raw, "failover-collector", late).is_err());
    assert!(resource_path("results/../resources-12.jsonl").is_err());
    assert!(resource_path("/foreign/results/resources-12.jsonl").is_err());
}

#[test]
fn sealed_journals_cannot_silently_disappear() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    assert!(journal::verify_fence(path, &json!({}), true).is_err());
    assert!(journal::verify_fence(path, &json!({}), false).is_ok());
    fs::write(
        path.join("fenced.json"),
        br#"{"actors_stopped":true,"histories":{"metrics":"one","logs":"two","traces":"three"}}"#,
    )
    .unwrap();
    let mut batches = json!({
        "metrics": {"history_sha256":"one"},
        "logs": {"history_sha256":"two"},
        "traces": {"history_sha256":"three"},
    });
    assert!(journal::verify_fence(path, &batches, true).is_ok());
    batches["metrics"]["history_sha256"] = "tampered".into();
    assert!(journal::verify_fence(path, &batches, true).is_err());
    batches.as_object_mut().unwrap().remove("metrics");
    assert!(journal::verify_fence(path, &batches, false).is_err());
}
