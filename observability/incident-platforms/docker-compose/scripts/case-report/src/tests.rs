use super::{Stamp, history, sha256};
use serde_json::{Map, json};
use std::{fs, path::Path};

#[test]
fn compaction_keeps_count_and_reports_truncated_ranges() {
    let ids: Vec<_> = (0..202).step_by(2).collect();
    let mut receipt = json!({"signals":{"metrics":{"counts":{"missing_acknowledged_ids":ids}}}});
    history::compact_ids(&mut receipt).unwrap();
    let counts = &receipt["signals"]["metrics"]["counts"];
    assert_eq!(counts["missing_acknowledged_ids_count"], 101);
    assert_eq!(counts["missing_acknowledged_ids_ranges_truncated"], true);
    let ranges = counts["missing_acknowledged_ids_ranges_start_inclusive_end_exclusive"]
        .as_array()
        .unwrap();
    assert_eq!(ranges.len(), 100);
    assert_eq!(ranges[99], json!([198, 199]));
    assert!(counts.get("missing_acknowledged_ids").is_none());
    assert!(history::compact_ids(&mut json!({"signals":{"metrics":null}})).is_err());
}

#[test]
fn reader_does_not_treat_missing_latency_as_a_completed_sample() {
    let path = Path::new("reads.jsonl");
    let raw=br#"{"signal":"traces","kind":"recent","result":"missing","query_ms":13.9,"sampled_ack_age_ms":42.5}
{"signal":"metrics","kind":"old","result":"visible","query_ms":37}"#;
    let result = history::reader(path, raw).unwrap();
    assert_eq!(result["counts"]["traces:recent:missing"], 1);
    assert_eq!(
        result["sampled_ack_age_ms"]["traces:recent:missing"]["p99"],
        42.5
    );
    assert_eq!(result["history_sha256"], sha256(raw));
    assert_eq!(
        result["native_query_ms"]["metrics:old:visible"]["p50"].as_u64(),
        Some(37)
    );
    assert!(
        history::reader(
            path,
            br#"{"signal":"traces","kind":"recent","result":"missing","query_ms":null}"#
        )
        .is_err()
    );
}

#[test]
fn resource_window_rejects_reused_same_kind_capture() {
    let raw = br#"{"type":"environment","run_id":17,"command":["make","ingress-case"]}
{"utc":"2026-11-28T00:00:00.030000Z"}
{"utc":"2026-11-28T00:00:00.080000Z"}
"#;
    let path = Path::new("resources-17.jsonl");
    let at = |s| Stamp::parse_from_rfc3339(s).unwrap();
    let matching = Some((
        at("2026-11-28T00:00:00.050000001Z"),
        at("2026-11-28T00:00:00.070000001Z"),
    ));
    assert!(history::resource_window(path, raw, "ingress-crash", matching).is_ok());
    let wrong = Some((
        at("2026-11-28T00:00:00.020000001Z"),
        at("2026-11-28T00:00:00.070000001Z"),
    ));
    assert!(history::resource_window(path, raw, "ingress-crash", wrong).is_err());
    assert!(history::resource_window(path, raw, "healthy", matching).is_err());
}

#[test]
fn verdict_needs_present_stopped_source_with_every_hash() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let mut witnesses = Map::new();
    assert!(history::verify_fence(path, path, &witnesses, true).is_err());
    assert!(history::verify_fence(path, path, &witnesses, false).is_ok());
    fs::write(
        path.join("fenced.json"),
        br#"{"actors_stopped":true,"histories":{"metrics":"a","logs":"b","traces":"c"}}"#,
    )
    .unwrap();
    for (signal, hash) in [("metrics", "a"), ("logs", "b"), ("traces", "c")] {
        witnesses.insert(format!("{signal}/requests.jsonl"), hash.into());
    }
    assert!(history::verify_fence(path, path, &witnesses, true).is_ok());
    witnesses.remove("metrics/requests.jsonl");
    assert!(history::verify_fence(path, path, &witnesses, false).is_err());
}

#[test]
fn cross_platform_fixture_requires_exact_shared_healthy_corpus() {
    let root = tempfile::tempdir().unwrap();
    let fixture = json!({"run":"aaaa0000aaaa0000aaaa0000aaaa0000", "payload_seed":"one"});
    let plan = root.path().join("corpus-plan.json");
    fs::write(plan, json!({"fixture": fixture}).to_string()).unwrap();
    let run = "bbbb0000bbbb0000bbbb0000bbbb0000";
    assert!(super::verify_fixture(root.path(), run, "healthy", &fixture).is_ok());
    assert!(super::verify_fixture(root.path(), run, "ingress-crash", &fixture).is_err());
    let mut wrong = fixture.clone();
    wrong["payload_seed"] = "two".into();
    assert!(super::verify_fixture(root.path(), run, "healthy", &wrong).is_err());
}
