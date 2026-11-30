use super::*;

fn bounds() -> Bounds {
    serde_json::from_value(json!({
        "markers": [
            {"phase": "before", "at":"2026-11-16T02:55:01.700000+00:00"},
            {"phase": "after", "at":"2026-11-16T02:55:02.900000+00:00"}
        ],
        "finished_at":"2026-11-16T02:55:03.000000+00:00"
    }))
    .unwrap()
}

#[test]
fn bounds_compare_request_completions_at_controller_precision() {
    let bounds = bounds();
    let timeline = Timeline::new(&bounds).unwrap();
    assert_eq!(
        timeline
            .phase(&json!("2026-11-16T02:55:02.899999999Z"))
            .unwrap(),
        0
    );
    assert_eq!(
        timeline
            .phase(&json!("2026-11-16T03:55:02.900000001+01:00"))
            .unwrap(),
        1
    );
    assert_eq!(timeline.seconds(0), 1.2);
    assert_eq!(timeline.seconds(1), 0.1);
    for invalid in ["2026-11-16T02:55:01.699999Z", "2026-11-16T02:55:03.000001Z"] {
        assert!(timeline.phase(&json!(invalid)).is_err());
    }
}

#[test]
fn duplicate_or_unordered_phases_are_rejected() {
    let mut config = bounds();
    config.markers[1].phase = config.markers[0].phase.clone();
    assert!(Timeline::new(&config).is_err());
    let mut config = bounds();
    config.markers.swap(0, 1);
    assert!(Timeline::new(&config).is_err());
}

#[test]
fn omitted_latency_is_legacy_but_null_is_invalid() {
    let missing = serde_json::from_str::<WriteEvent>(r#"{"stage":"ack","count":1}"#).unwrap();
    assert!(missing.latency_ms.is_none());
    assert!(
        serde_json::from_str::<WriteEvent>(r#"{"stage":"ack","count":1,"latency_ms":null}"#)
            .is_err()
    );
}

#[test]
fn preserves_wrong_and_stale_failures_after_recovery() {
    let mut phase = Phase::default();
    for (outcome, latency) in [(ReadOutcome::Wrong, 10), (ReadOutcome::Stale, 2)] {
        phase
            .read(ReadEvent {
                at: Value::Null,
                outcome,
                latency_ms: latency.into(),
            })
            .unwrap();
    }
    let mut failures = Vec::new();
    phase.failures("after", &mut failures);
    assert_eq!(
        failures,
        [
            "after: incorrect baseline values",
            "after: no successful live reads",
            "after: baseline missing/stale after native recovery"
        ]
    );
    let report = phase.report(0.5);
    assert_eq!(report["read_unsuccessful_p50_ms"].as_u64(), Some(2));
    assert_eq!(report["read_unsuccessful_p99_ms"].as_u64(), Some(10));
    assert_eq!(report["read_ok_per_second"], 0.0);
}
