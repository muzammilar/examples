use super::*;
use std::{
    os::unix::fs::symlink,
    time::{Duration, SystemTime},
};

#[test]
fn resources_never_subtract_across_containers_or_hide_resets() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("resources.jsonl");
    let sample = |stamp: u64, id, cpu, io| {
        json!({
            "type":"sample", "monotonic_ns":stamp * 1_000_000_000,
            "actors":[{"container_id":id,"image_id":"pinned","counters":{
                "cpu.stat":[format!("usage_usec {cpu}")],"memory.current":["1024"],"io.stat":[format!("254:0 wbytes={io}")]}}]
        })
    };
    let write = |rows: &[Value]| {
        fs::write(
            &path,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
    };
    write(&[
        sample(1, "old", 1_000_000, 50),
        sample(3, "old", 2_000_000, 90),
        sample(5, "new", 100_000, 5),
        sample(7, "new", 600_000, 15),
    ])?;
    let report = resources::summarize(&path)?;
    assert_eq!(report["sampled_counter_deltas"]["cpu_core_seconds"], 1.5);
    assert_eq!(report["sampled_counter_deltas"]["wbytes"], 50.0);
    assert_eq!(
        report["cpu_pct_one_core_per_container_interval"]["max"],
        50.0
    );
    write(&[sample(1, "old", 100, 50), sample(3, "old", 10, 90)])?;
    assert!(
        resources::summarize(&path)
            .unwrap_err()
            .to_string()
            .contains("Nonmonotonic")
    );
    write(&[sample(1, "old", 100, 50), sample(3, "old", 200, 40)])?;
    assert!(
        resources::summarize(&path)
            .unwrap_err()
            .to_string()
            .contains("Device I/O counter reset")
    );
    write(&[])?;
    assert_eq!(
        resources::summarize(&path)?["cpu_pct_one_core_per_container_interval"],
        Value::Null
    );
    assert_eq!(quantiles(&mut []), Value::Null);
    Ok(())
}

#[test]
fn readbacks_keep_original_order_failure_and_raw_hash() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let cases = root.path().join("cases");
    let case = cases.join("failed-case");
    let readback = |label| case.join("readbacks").join(label).join("readback.json");
    for (label, passed, time) in [("z-earlier", false, 1), ("a-later", true, 2)] {
        let path = readback(label);
        fs::create_dir_all(path.parent().unwrap())?;
        let raw = json!({"common_projection_passed":passed,"signals":{"traces":{"counts":{"missing_acknowledged_ids":(0..100).collect::<Vec<_>>()}}}}).to_string();
        fs::write(&path, &raw)?;
        File::open(path)?.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(time))?;
    }
    let reports = readbacks(&case, &cases)?;
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["common_projection_passed"], false);
    assert_eq!(reports[1]["common_projection_passed"], true);
    let stored = fs::read(readback("z-earlier"))?;
    assert_eq!(
        reports[0]["raw_report_sha256"],
        format!("{:x}", Sha256::digest(stored))
    );
    let counts = &reports[0]["signals"]["traces"]["counts"];
    assert_eq!(counts["missing_acknowledged_ids_count"], 100);
    assert_eq!(
        counts["missing_acknowledged_ids_sample"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    fs::write(readback("a-later"), br#"{"signals":{"traces":null}}"#)?;
    assert!(
        readbacks(&case, &cases)
            .unwrap_err()
            .to_string()
            .contains("Expected readback signal object")
    );
    fs::write(readback("a-later"), b"{}")?;
    symlink(root.path(), case.join("readbacks/linked-cut"))?;
    assert!(readbacks(&case, &cases).is_err());
    Ok(())
}

#[test]
fn selected_reads_require_latency_but_unselected_diagnostics_do_not() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("reads.jsonl");
    for row in [
        json!({"signal":"logs","kind":"recent","result":"visible"}),
        json!({"signal":"logs","kind":"old","result":"timeout","query_ms":null}),
        json!({"signal":"traces","kind":"old","result":"timeout","query_ms":"broken"}),
    ] {
        fs::write(&path, format!("{row}\n"))?;
        assert!(
            live_reads(&path)
                .unwrap_err()
                .to_string()
                .contains("query latency")
        );
    }
    fs::write(
        &path,
        concat!(
            "{\"signal\":\"logs\",\"kind\":\"diagnostic\",\"result\":\"ignored\"}\n",
            "{\"signal\":\"logs\",\"kind\":\"recent\",\"result\":\"visible\",\"query_ms\":2.5}\n",
        ),
    )?;
    let result = live_reads(&path)?.unwrap();
    assert_eq!(result["logs"]["recent"]["query_latency_ms"]["count"], 1);
    assert_eq!(result["logs"]["recent"]["query_latency_ms"]["mean"], 2.5);
    Ok(())
}
