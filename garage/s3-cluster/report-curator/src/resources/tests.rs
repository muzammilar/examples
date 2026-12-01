use super::*;

fn run(rows: &[Value]) -> Result<Value> {
    let mut log = String::new();
    for row in rows {
        log.push_str(&row.to_string());
        log.push('\n');
    }
    reduce(Path::new("resources-9.jsonl"), log.as_bytes())
}

fn sample(second: u64, cpu: u64, written: u64, network: u64) -> Value {
    json!({"type":"resources","actors":[{"id":"owned","names":["/garage0"],"counters":{
        "read":format!("2026-11-27T13:00:0{second}.123456789Z"),
        "cpu_stats":{"cpu_usage":{"total_usage":cpu}},
        "memory_stats":{"usage":4096},
        "networks":{"eth0":{"rx_bytes":network,"tx_bytes":network}},
        "blkio_stats":{"io_service_bytes_recursive":[{"op":"Write","value":written}]},
    }}]})
}

#[test]
fn only_cpu_and_disk_counters_contribute_to_the_original_resets() {
    let result = run(&[
        json!({"type":"environment","command":["make","failover"]}),
        sample(0, 2_000_000_000, 100, 300),
        sample(1, 3_000_000_000, 140, 100),
        sample(2, 500_000_000, 20, 200),
    ])
    .unwrap();
    let actor = &result["actors"][0];
    assert_eq!(
        actor["counter_deltas"],
        json!({"cpu_core_s":1.5,"disk_write_bytes":60})
    );
    assert_eq!(actor["counter_resets"], 2);
    assert_eq!(actor["cpu_utilization_pct_one_core_min"], 100.0);
    assert_eq!(actor["cpu_utilization_pct_one_core_max"], 100.0);
    assert_eq!(result["sampled_aggregate_memory_peak_bytes"], 4096);
}

#[test]
fn disk_byte_deltas_are_exact_and_unavailable_columns_are_omitted() {
    let first = (1_u64 << 53) + 1;
    let result = run(&[
        json!({"type":"environment"}),
        sample(0, 100, first, 1),
        sample(1, 200, first + 1, 2),
    ])
    .unwrap();
    let deltas = &result["actors"][0]["counter_deltas"];
    assert_eq!(deltas["disk_write_bytes"], 1);
    assert!(deltas.get("disk_read_bytes").is_none());
    assert!(deltas.get("disk_write_ios").is_none());
}

#[test]
fn stale_samples_cannot_replace_the_counter_baseline() {
    let mut stale = sample(0, 500_000_000, 25, 100);
    stale["actors"][0]["counters"]["memory_stats"]["usage"] = 999_999.into();
    let mut unavailable = stale.clone();
    unavailable["actors"][0]["counters"]["read"] = "0001-01-01T00:00:00Z".into();
    let result = run(&[
        json!({"type":"environment"}),
        unavailable,
        sample(0, 1_000_000_000, 100, 100),
        sample(1, 2_000_000_000, 140, 100),
        stale,
        sample(2, 2_500_000_000, 160, 200),
    ])
    .unwrap();
    let actor = &result["actors"][0];
    assert_eq!(result["rejected_stale_samples"], 2);
    assert_eq!(result["sampled_aggregate_memory_peak_bytes"], 4096);
    assert_eq!(actor["samples"], 3);
    assert!(actor.get("counter_resets").is_none());
    assert_eq!(
        actor["counter_deltas"],
        json!({"cpu_core_s":1.5,"disk_write_bytes":60})
    );
}

#[test]
fn collector_miss_is_distinct_from_invalid_counter_payload() {
    let environment = json!({"type":"environment"});
    let missing =
        json!({"type":"resources","actors":[{"id":"owned","collector_error":"terminated"}]});
    assert_eq!(
        run(&[environment.clone(), missing]).unwrap()["actors"],
        json!([])
    );
    let broken = json!({"type":"resources","actors":[{"id":"owned","counters":null}]});
    assert!(run(&[environment, broken]).is_err());
}

#[test]
fn journals_cannot_rebind_samples_to_another_environment() {
    let environment = json!({"type":"environment"});
    let sample = sample(0, 100, 100, 100);
    assert!(run(&[sample.clone(), environment.clone()]).is_err());
    assert!(run(&[environment.clone(), sample, environment.clone()]).is_err());
    assert!(run(&[environment, json!({"type":"events","actors":[]})]).is_err());
}

fn native_rows() -> Vec<Value> {
    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    let observer = json!({"source_sha256":"a".repeat(64),"binary_sha256":"b".repeat(64),
        "docker_endpoint":"unix:///owned/fake.sock","root":root,"project":"garage-s3-cluster","epoch_keys":true});
    let mut rows = vec![json!({"type":"environment","run_id":42,"observer":observer})];
    for (second, cpu, written, epoch) in [
        (0, 10, 100, "2026-11-27T12:59:59Z"),
        (1, 12, 120, "2026-11-27T12:59:59Z"),
        (6, 100, 1000, "2026-11-27T13:00:04Z"),
        (7, 103, 1030, "2026-11-27T13:00:04Z"),
    ] {
        let mut row = sample(second, cpu * 1_000_000_000, written, 0);
        let id = "d".repeat(64);
        row["actors"][0]["id"] = json!([id, epoch]).to_string().into();
        row["actors"][0]["configuration"] = json!({"container_id":id,"started_at":epoch});
        rows.push(row);
    }
    rows
}

fn sealed(root: &Path, raw: &str, header: &Value) -> std::path::PathBuf {
    let path = root.join("resources-42.jsonl");
    fs::write(&path, raw).unwrap();
    let proof = json!({"run_id":42,"observer":header["observer"],"stream_sha256":format!("{:x}",Sha256::digest(raw.as_bytes())),
        "complete":true,"controller_exit_code":0,"interrupted_by":null,"collector_error":null});
    fs::write(root.join("resource-observation-42.json"), proof.to_string()).unwrap();
    path
}

#[test]
fn native_same_id_restart_excludes_cross_epoch_work() {
    let rows = native_rows();
    let result = run(&rows).unwrap();
    let actors = result["actors"].as_array().unwrap();
    assert_eq!(actors.len(), 2);
    assert_eq!(actors[0]["counter_deltas"]["cpu_core_s"], 2.0);
    assert_eq!(actors[1]["counter_deltas"]["cpu_core_s"], 3.0);
    assert_eq!(actors[0]["counter_deltas"]["disk_write_bytes"], 20);
    assert_eq!(actors[1]["counter_deltas"]["disk_write_bytes"], 30);
    assert_eq!(result["collector_gap_actor_samples"], 0);
    let mut bad = rows.clone();
    bad[1]["actors"][0]["id"] = "d".repeat(64).into();
    assert!(run(&bad).is_err());
    bad = rows;
    bad[1]["actors"][0]["counters"]["read"] = "2026-11-27T12:59:58Z".into();
    assert!(run(&bad).is_err());
}

#[test]
fn native_resource_report_requires_exact_successful_sealed_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let rows = native_rows();
    let raw = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
    let path = sealed(&root, &raw, &rows[0]);
    assert_eq!(
        report(&path).unwrap()["actors"].as_array().unwrap().len(),
        2
    );
    let receipt = root.join("resource-observation-42.json");
    let old: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(
        report(&path).unwrap()["observer_completion_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&receipt).unwrap()))
    );
    for (key, value) in [
        ("complete", json!(false)),
        ("complete", json!("true")),
        ("controller_exit_code", json!(0.0)),
        ("run_id", json!(43)),
        ("collector_error", json!("capture failed")),
        ("interrupted_by", json!(15)),
    ] {
        let mut bad = old.clone();
        bad[key] = value;
        fs::write(&receipt, bad.to_string()).unwrap();
        assert!(report(&path).is_err(), "{key}");
    }
    fs::write(&receipt, old.to_string()).unwrap();
    fs::write(&path, format!("{raw}{{}}\n")).unwrap();
    assert!(report(&path).is_err());
    fs::write(&path, &raw).unwrap();
    fs::remove_file(&receipt).unwrap();
    assert!(report(&path).is_err());
}

#[test]
fn native_valid_json_without_last_lf_is_not_a_complete_capture() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let rows = native_rows();
    let raw = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
    let path = sealed(&root, raw.trim_end_matches('\n'), &rows[0]);
    assert!(report(&path).is_err());
}
