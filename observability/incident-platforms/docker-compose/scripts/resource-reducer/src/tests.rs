use super::*;

fn row(phase: &str, time: &str, id: &str, cpu: u64, network: u64) -> Value {
    json!({"type":"resources","phase":phase,"actors":[{"id":id,"names":[id],
        "counters":{"read":time,"cpu_stats":{"cpu_usage":{"total_usage":cpu}},
        "memory_stats":{"usage":1024},"networks":{"eth0":{"rx_bytes":network,"tx_bytes":32}}}}]})
}

fn replay(rows: &[Value], prefix: Option<&str>) -> Result<Value> {
    let mut input = String::from("{\"type\":\"environment\"}\n");
    for row in rows {
        input.push_str(&row.to_string());
        input.push('\n');
    }
    reduce(
        Path::new("results/resources-17.jsonl"),
        input.as_bytes(),
        prefix,
    )
}

#[test]
fn preserves_filtered_windows_and_exact_native_byte_deltas() {
    let large = (1_u64 << 53) + 1;
    let rows = [
        row("setup", "2026-11-28T00:00:00Z", "setup", 1, 1),
        row(
            "live-publish:one",
            "2026-11-28T00:00:01.123456987Z",
            "writer",
            1_000_000,
            large,
        ),
        row(
            "fault:one",
            "2026-11-28T00:00:02.123456123Z",
            "writer",
            2_000_000,
            large + 1,
        ),
    ];
    let output = replay(&rows, Some("live-publish:,fault:")).unwrap();
    let actors = output["actors"].as_array().unwrap();
    assert_eq!(actors.len(), 1);
    assert_eq!(actors[0]["name"], "writer");
    assert_eq!(actors[0]["observed_s"], 1.0);
    assert_eq!(actors[0]["counter_deltas"]["network_rx_bytes"], 1);
    assert_eq!(
        actors[0]["container_lifetime_counters_at_last_sample"]["network_rx_bytes"],
        large + 1
    );
}

#[test]
fn historical_decreasing_counters_count_a_reset_without_interval_cpu() {
    let output = replay(
        &[
            row("fault", "2026-11-28T00:00:01Z", "writer", 2_000_000_000, 50),
            row(
                "recovery",
                "2026-11-28T00:00:02Z",
                "writer",
                100_000_000,
                12,
            ),
        ],
        None,
    )
    .unwrap();
    let actor = &output["actors"][0];
    assert_eq!(actor["counter_resets"], 2);
    assert_eq!(actor["counter_deltas"]["cpu_core_s"], 0.1);
    assert_eq!(actor["counter_deltas"]["network_rx_bytes"], 12);
    assert!(actor.get("cpu_utilization_pct_one_core_min").is_none());
}

#[test]
fn empty_filtered_window_is_distinct_from_a_malformed_sample() {
    assert_eq!(
        replay(&[], Some("fault:")).unwrap()["sampled_aggregate_memory_mean_bytes"],
        Value::Null
    );
    assert!(replay(&[json!({"type":"resources","actors":null})], None).is_err());
}

#[test]
fn unavailable_and_stale_samples_cannot_replace_a_valid_baseline() {
    let mut zero = row("setup", "0001-01-01T00:00:00Z", "writer", 0, 0);
    zero["actors"][0]["counters"]["memory_stats"]["usage"] = 999_999.into();
    let first = row("setup", "2026-11-28T00:00:01Z", "writer", 1_000_000_000, 50);
    let stale = [
        row("fault", "2026-11-28T00:00:00Z", "writer", 100_000_000, 12),
        row("fault", "2026-11-28T00:00:01Z", "writer", 100_000_000, 12),
    ];
    let last = row(
        "recovery",
        "2026-11-28T00:00:02Z",
        "writer",
        2_000_000_000,
        63,
    );
    let [older, repeated] = stale;
    let output = replay(&[zero, first, older, repeated, last], None).unwrap();
    let actor = &output["actors"][0];
    assert_eq!(output["rejected_stale_samples"], 3);
    assert_eq!(output["sampled_aggregate_memory_peak_bytes"], 1024);
    assert_eq!(output["sampled_aggregate_memory_mean_bytes"], 1024.0);
    assert_eq!(actor["samples"], 2);
    assert_eq!(actor["observed_s"], 1.0);
    assert_eq!(actor["cpu_utilization_pct_one_core_min"], 100.0);
    assert_eq!(actor["counter_deltas"]["cpu_core_s"], 1.0);
    assert_eq!(actor["counter_deltas"]["network_rx_bytes"], 13);
    assert!(actor.get("counter_resets").is_none());
}

#[test]
fn valid_zero_memory_and_submicrosecond_progress_in_partial_frames() {
    let first = row("live", "2026-11-28T00:00:01.000000123Z", "writer", 5, 50);
    let mut next = row("live", "2026-11-28T00:00:01.000000456Z", "writer", 6, 54);
    next["actors"][0]["counters"]["memory_stats"]["usage"] = 0.into();
    let unavailable = row("live", "0001-01-01T00:00:00Z", "reader", 0, 0);
    next["actors"]
        .as_array_mut()
        .unwrap()
        .push(unavailable["actors"][0].clone());
    let output = replay(&[first, next], None).unwrap();
    assert_eq!(output["rejected_stale_samples"], 1);
    assert_eq!(output["sampled_aggregate_memory_mean_bytes"], 512.0);
    let actor = &output["actors"][0];
    assert_eq!(actor["samples"], 2);
    assert_eq!(actor["observed_s"], 333e-9);
    assert_eq!(actor["counter_deltas"]["network_rx_bytes"], 4);
}

#[test]
fn a_resource_stream_has_exactly_one_initial_environment() {
    let path = Path::new("resources.jsonl");
    for input in [
        "{\"type\":\"environment\"}\n{\"type\":\"environment\"}\n",
        "{\"type\":\"resources\",\"actors\":[]}\n{\"type\":\"environment\"}\n",
        "{\"type\":\"environment\"}\n{\"type\":\"other\",\"actors\":[]}\n",
    ] {
        assert!(reduce(path, input.as_bytes(), None).is_err());
    }
}
