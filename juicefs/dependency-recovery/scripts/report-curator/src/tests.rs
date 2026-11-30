use super::*;
use std::os::unix::fs::symlink;

fn save(path: &Path, value: Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(&value).map_err(io::Error::other)?)
}

#[test]
fn failed_phase_is_published_with_separate_ambiguous_and_completed_events() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let phase = root.join("results/outage-1");
    fs::create_dir_all(&phase)?;
    fs::create_dir(root.join("reports"))?;
    let status = json!({"name": "outage", "passed": false, "error": "warm mount"});
    save(&phase.join("status.json"), status.clone())?;
    let observation =
        json!({"complete": false, "error": "capture failed", "controller_exit_code": 1});
    save(
        &phase.join("resource-observation.json"),
        observation.clone(),
    )?;
    fs::write(
        phase.join("files-writer-attempt.log"),
        concat!(
            "ignored Compose diagnostic\n",
            "{bad JSON}\n",
            "{\"event\":\"ack\",\"duration_ms\":1,\"utc_end_ms\":50}\n",
            "{\"event\":\"ambiguous\",\"duration_ms\":2,\"sequence\":1,\"run\":\"r\",\"error\":\"timeout\"}\n",
            "{\"event\":\"ack\",\"duration_ms\":3,\"utc_end_ms\":70}\n",
            "{\"event\":\"ack\",\"duration_ms\":100,\"utc_end_ms\":200}"
        ),
    )?;
    let path = publish(root)?;
    let report = evidence(&path)?.unwrap();
    let row = &report["phases"][0];
    assert_eq!(row["passed"], false);
    assert_eq!(row["error"], "warm mount");
    assert_eq!(row["resource_observation"], observation);
    assert_eq!(row["ambiguous_publications"].as_array().unwrap().len(), 1);
    assert_eq!(row["write_success"]["n"], 2);
    assert_eq!(row["write_success"]["mean_ms"], 2.0);
    assert_eq!(row["largest_ack_completion_gap_ms"], 20);
    assert_eq!(evidence(&phase.join("status.json"))?.unwrap(), status);

    let previous = fs::read(&path)?;
    fs::write(phase.join("status.json"), b"{}")?;
    assert!(publish(root).is_err());
    assert_eq!(fs::read(path)?, previous);
    Ok(())
}

#[test]
fn counters_do_not_cross_restarts_and_missing_samples_stay_visible() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("resources-1.jsonl");
    let actor = |epoch, timestamp, cpu, write| {
        json!({
            "id": "same-container",
            "configuration": {"role": "metadata", "started_at": epoch},
            "counters": {
                "read": timestamp,
                "cpu_stats": {"cpu_usage": {"total_usage": cpu}},
                "memory_stats": {"usage": 1024, "stats": {"inactive_file": 256}},
                "blkio_stats": {"io_service_bytes_recursive": [{"op": "Write", "value": write}]},
                "networks": {"eth0": {"rx_bytes": 10, "tx_bytes": 20}},
            },
        })
    };
    let rows = [
        json!({"environment": {"scope": "test"}}),
        json!({"actors": [actor("first", "1970-01-01T00:00:01Z", 500, 10)]}),
        json!({"actors": [actor("first", "1970-01-01T00:00:02Z", 1_000_000_500, 20)]}),
        json!({"actors": [actor("first", "1970-01-01T00:00:01.5Z", 500_000_500, 15)]}),
        json!({"actors": [actor("first", "1970-01-01T00:00:02.5Z", 750_000_500, 17)]}),
        json!({"actors": [actor("first", "1970-01-01T00:00:03Z", 1_300_000_500, 23)]}),
        json!({"actors": [actor("restarted", "1970-01-01T00:00:04Z", 10, 40)]}),
        json!({"actors": [{"id": "gone", "collector_error": "stopped"}]}),
    ];
    let text = rows.iter().map(|v| format!("{v}\n")).collect::<String>();
    fs::write(&path, &text)?;
    let report = resources::summarize(&path)?;
    assert_eq!(report["samples"], 4);
    assert_eq!(report["collector_errors"], 3);
    assert_eq!(report["rejected_epoch_samples"], 2);
    assert_eq!(report["epochs_per_role"]["metadata"], 2);
    assert_eq!(report["observed_native_deltas"]["cpu_ns"], 1_300_000_000);
    assert_eq!(report["observed_native_deltas"]["write_bytes"], 13);
    assert_eq!(report["sampled_cpu_peak_percent_one_core_100"], 100.0);
    assert_eq!(report["sampled_working_set_peak_bytes"], 768);

    fs::write(&path, text.trim_end())?;
    assert_eq!(resources::summarize(&path)?, report);
    fs::write(&path, text.trim_end_matches(['}', '\n']))?;
    assert!(resources::summarize(&path).is_err());
    Ok(())
}

#[test]
fn malformed_resource_shapes_cannot_replace_the_report() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let phase = root.join("results/probe");
    fs::create_dir_all(&phase)?;
    fs::create_dir(root.join("reports"))?;
    save(&phase.join("status.json"), json!({"passed": false}))?;
    let journal = phase.join("resources-1.jsonl");
    let actor = json!({
        "id": "metadata",
        "configuration": {"role": "metadata", "started_at": "first"},
        "counters": {
            "read": "1970-01-01T00:00:01Z",
            "cpu_stats": {"cpu_usage": {"total_usage": 0}},
            "blkio_stats": {"io_service_bytes_recursive": null},
            "networks": null,
            "memory_stats": {},
        },
    });
    let write_actors = |actors: Value| {
        let row = json!({"actors": actors});
        fs::write(&journal, format!("{{\"environment\":{{}}}}\n{row}\n"))
    };
    write_actors(json!([
        actor,
        {"configuration": {}, "counters": {"cpu_stats": {"cpu_usage": null}, "read": ""}},
        {"configuration": {}, "counters": {"cpu_stats": {"cpu_usage": {}}, "read": null}},
        {},
    ]))?;
    let path = publish(root)?;
    let previous = fs::read(&path)?;
    let report = parse(&previous, &path)?;
    assert_eq!(report["phases"][0]["resources"]["samples"], 1);
    assert_eq!(report["phases"][0]["resources"]["collector_errors"], 3);

    for (at, wrong) in [
        ("/counters", json!(null)),
        ("/counters/cpu_stats", json!([1])),
        ("/counters/cpu_stats/cpu_usage", json!("bad CPU shape")),
        ("/counters/cpu_stats/cpu_usage/total_usage", json!("1000")),
        ("/counters/read", json!(123)),
        ("/counters/read", json!("not a timestamp")),
        ("/counters/blkio_stats", json!("bad block I/O shape")),
        (
            "/counters/blkio_stats/io_service_bytes_recursive",
            json!({"read":1}),
        ),
        ("/counters/networks", json!([{"rx_bytes": 10}])),
        ("/counters/memory_stats", json!([1024])),
        ("/counters/memory_stats", json!({"stats": null})),
    ] {
        let mut malformed = actor.clone();
        *malformed.pointer_mut(at).unwrap() = wrong;
        write_actors(json!([malformed]))?;
        assert!(publish(root).is_err(), "accepted {at}");
        assert_eq!(fs::read(&path)?, previous);
    }
    fs::write(&journal, "{\"environment\":{}}\n{}\n")?;
    assert_eq!(resources::summarize(&journal)?["samples"], 0);
    for wrong in [
        "null",
        "{\"actors\":null}",
        "{\"actors\":123}",
        "{\"actors\":[null]}",
    ] {
        fs::write(&journal, format!("{{\"environment\":{{}}}}\n{wrong}\n"))?;
        assert!(publish(root).is_err(), "accepted {wrong}");
        assert_eq!(fs::read(&path)?, previous);
    }
    Ok(())
}

#[test]
fn rejects_external_links_and_oversized_records_without_replacing_reports() -> io::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    let phase = root.join("results/probe");
    fs::create_dir_all(&phase)?;
    fs::create_dir(root.join("reports"))?;
    save(&phase.join("status.json"), json!({"passed": false}))?;
    let report = root.join("results/current-report.json");
    let outside = root.join("outside.json");
    fs::write(&outside, "untouched")?;
    symlink(&outside, &report)?;
    assert!(publish(root).is_err());
    assert_eq!(fs::read_to_string(&outside)?, "untouched");
    fs::remove_file(&report)?;
    symlink(&outside, phase.join("fixture.json"))?;
    assert!(summarize(root).is_err());
    fs::remove_file(phase.join("fixture.json"))?;
    fs::write(
        phase.join("files-reader-oversized.log"),
        vec![b'x'; LINE_LIMIT + 1],
    )?;
    assert!(
        publish(root)
            .unwrap_err()
            .to_string()
            .contains("Oversized journal")
    );
    assert!(!report.exists());
    Ok(())
}
