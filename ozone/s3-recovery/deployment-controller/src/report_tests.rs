use super::*;

fn fixture(name: &str) -> Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("Controller has no example parent")?
        .join(".build/report-tests")
        .join(format!("{name}-{}", state::unique_name()?));
    fs::create_dir_all(&root)?;
    Ok(root)
}

#[test]
fn retains_failed_active_and_retired_cases_and_rejects_duplicates() -> Result<()> {
    let root = fixture("case-discovery")?;
    for (location, name, passed) in [
        ("cases", "run-3", true),
        ("retired/first/cases", "run-1", false),
        ("retired/second/cases", "run-2", true),
    ] {
        let directory = root.join(location).join(name);
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("fixture.json"), b"{}")?;
        fs::write(
            directory.join("case-status.json"),
            serde_json::to_vec(&json!({"passed":passed}))?,
        )?;
    }
    let cases = case_directories(&root)?;
    assert_eq!(
        cases.keys().map(String::as_str).collect::<Vec<_>>(),
        ["run-1", "run-2", "run-3"]
    );
    assert_eq!(
        read(&cases["run-1"].join("case-status.json"))?["passed"],
        false
    );
    let duplicate = root.join("retired/third/cases/run-1");
    fs::create_dir_all(&duplicate)?;
    fs::write(duplicate.join("fixture.json"), b"{}")?;
    assert!(
        case_directories(&root)
            .unwrap_err()
            .to_string()
            .contains("Duplicate case identity/path")
    );
    Ok(())
}

#[test]
fn nearest_rank_and_empty_latency_keep_historical_sample_scope() {
    assert_eq!(latency(vec![]), json!({"count":0,"unit":"us"}));
    assert_eq!(
        latency(vec![30, 10, 20]),
        json!({"count":3,"unit":"us","min":10,"max":30,"p50":20,"p95":30,"p99":30,"p999":30})
    );
}

#[test]
fn parity_rounding_is_bounded_and_never_applies_to_counts_or_identity() {
    let base = 1.0f64;
    assert!(
        compare_historical(
            &json!(base),
            &json!(f64::from_bits(base.to_bits() + 4)),
            "rate"
        )
        .is_ok()
    );
    assert!(
        compare_historical(
            &json!(base),
            &json!(f64::from_bits(base.to_bits() + 5)),
            "rate"
        )
        .is_err()
    );
    assert!(compare_historical(&json!(1u64), &json!(1.0f64), "count").is_err());
    assert!(compare_historical(&json!(10u64), &json!(11u64), "count").is_err());
    assert!(compare_historical(&json!(true), &json!(false), "passed").is_err());
    assert!(compare_historical(&json!("original"), &json!("changed"), "source").is_err());
    assert!(compare_historical(&json!(["a", "b"]), &json!(["b", "a"]), "actors").is_err());
    assert!(compare_historical(&json!({"a": 1}), &json!({"a": 1,"extra":2}), "fields").is_err());
}

fn publication_fixture() -> Result<PathBuf> {
    let root = fixture("publication-gate")?;
    fs::create_dir_all(root.join("reports"))?;
    let case = root.join("results/cases/run-1");
    fs::create_dir_all(&case)?;
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        serde_json::to_vec(&json!({"built_source_sha256":"preserved historical manifest"}))?,
    )?;
    fs::write(
        root.join("results/native-verification-io-1.json"),
        b"{\"before\":{},\"after\":{}}",
    )?;
    fs::write(case.join("fixture.json"), b"{\"run\":\"run-1\"}")?;
    fs::write(case.join("case-status.json"), b"{\"passed\":true}")?;
    fs::write(case.join("writer.jsonl"), b"")?;
    let row = json!({"outcome":"ack","at_ns":1,"item":{"bytes":4}});
    fs::write(case.join("multipart.jsonl"), format!("{row}\n"))?;
    let mut baseline = curate(&root)?;
    baseline
        .as_object_mut()
        .unwrap()
        .remove("native_controller_replay");
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        serde_json::to_vec(&baseline)?,
    )?;
    fs::write(
        root.join("results/native-report.json"),
        b"prior complete publication",
    )?;
    Ok(root)
}

#[test]
fn publication_refuses_missing_historical_case_before_replacing_report() -> Result<()> {
    let root = publication_fixture()?;
    fs::rename(root.join("results/cases/run-1"), root.join("retained-case"))?;
    let error = publish(&root).unwrap_err().to_string();
    assert!(
        error.contains("Historical raw replay differs at cases"),
        "{error}"
    );
    assert_eq!(
        fs::read(root.join("results/native-report.json"))?,
        b"prior complete publication"
    );
    Ok(())
}

#[test]
fn publication_refuses_missing_historical_multipart_before_replacing_report() -> Result<()> {
    let root = publication_fixture()?;
    fs::rename(
        root.join("results/cases/run-1/multipart.jsonl"),
        root.join("retained-multipart.jsonl"),
    )?;
    let error = publish(&root).unwrap_err().to_string();
    assert!(
        error.contains("Historical raw replay differs at cases/0/"),
        "{error}"
    );
    assert_eq!(
        fs::read(root.join("results/native-report.json"))?,
        b"prior complete publication"
    );
    Ok(())
}

fn native_only_fixture() -> Result<PathBuf> {
    let root = fixture("native-only-publication")?;
    let results = root.join("results");
    let case = results.join("native-state/cases/run-1");
    fs::create_dir_all(&case)?;
    fs::create_dir(root.join("reports"))?;
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        b"{\"historical\":true}\n",
    )?;
    let write = |path: &Path, value: Value| -> Result<()> {
        fs::write(path, serde_json::to_vec(&value)?)?;
        Ok(())
    };
    write(
        &results.join("native-ownership.json"),
        json!({"generation":"native-one"}),
    )?;
    write(
        &results.join("native-case-inventory.json"),
        json!({"generation":"native-one","cases":{"run-1":{"kind":"fault"}}}),
    )?;
    write(
        &case.join("fixture.json"),
        json!({"run":"run-1","objects":1,"payload_bytes":4}),
    )?;
    write(&case.join("case-status.json"), json!({"passed":true}))?;
    let item =
        json!({"key":"cases/run-1/object-0000000000000000","bytes":4,"sha256":"a".repeat(64)});
    fs::write(
        case.join("writer.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"outcome":"invoked","item":item}),
            json!({"outcome":"ack","item":item})
        ),
    )?;
    write(
        &case.join("writer-done.json"),
        json!({"attempted":1,"acknowledged":1,"ambiguous":0}),
    )?;
    fs::write(
        case.join("live-reader.jsonl"),
        b"{\"kind\":\"old\",\"result\":\"ok\"}\n{\"kind\":\"recent\",\"result\":\"ok\"}\n",
    )?;
    write(
        &case.join("verify-1.json"),
        json!({"passed":true,"acknowledged":1}),
    )?;
    write(
        &case.join("controller-outcome.json"),
        json!({"action_passed":true}),
    )?;
    crate::history::seal_case(&case)?;
    Ok(root)
}

#[test]
fn native_only_mode_references_historical_report_without_claiming_replay() -> Result<()> {
    let root = native_only_fixture()?;
    let original = fs::read(root.join("reports/QUALIFICATION.json"))?;
    assert!(!legacy_footprints(&root)?);
    let output = publication_payload(&root)?;
    assert_eq!(output["historical_evidence"]["raw_replayed"], false);
    assert_eq!(
        output["historical_evidence"]["historical_parity_established"],
        false
    );
    assert_eq!(
        output["historical_evidence"]["report_sha256"],
        hash(&root.join("reports/QUALIFICATION.json"))?
    );
    assert!(output.get("cases").is_none());
    assert!(output.get("built_source_sha256").is_none());
    assert_eq!(
        output["native_controller_runs"]["generations"][0]["complete_native_body_evidence"],
        true
    );
    assert!(
        replay(&root)
            .unwrap_err()
            .to_string()
            .contains("Historical raw evidence unavailable")
    );
    assert_eq!(fs::read(root.join("reports/QUALIFICATION.json"))?, original);
    Ok(())
}

#[test]
fn any_partial_historical_footprint_keeps_the_strict_replay_gate() -> Result<()> {
    for marker in [
        "cases",
        "retired",
        "native-verification-io-partial.json",
        "resources-partial.jsonl",
    ] {
        let root = native_only_fixture()?;
        let path = root.join("results").join(marker);
        if marker.contains('.') {
            fs::write(path, b"{}\n")?;
        } else {
            fs::create_dir(path)?;
        }
        assert!(legacy_footprints(&root)?);
        assert!(
            publication_payload(&root).is_err(),
            "Partial legacy evidence must never select native-only mode: {marker}"
        );
    }
    Ok(())
}

#[test]
fn empty_or_incomplete_native_evidence_cannot_qualify_without_legacy_raw() -> Result<()> {
    let root = fixture("empty-publication")?;
    fs::create_dir(root.join("results"))?;
    fs::create_dir(root.join("reports"))?;
    fs::write(root.join("reports/QUALIFICATION.json"), b"{}")?;
    assert!(
        publication_payload(&root)
            .unwrap_err()
            .to_string()
            .contains("No complete native source evidence")
    );
    let root = native_only_fixture()?;
    fs::remove_file(root.join("results/native-state/cases/run-1/source-seal.json"))?;
    assert!(publication_payload(&root).is_err());
    Ok(())
}

#[test]
fn native_io_requires_an_unchanged_epoch_and_nonnegative_counters() -> Result<()> {
    let before = json!({"container_id":"owned","started_at":"first","observed_at_ns":1_000_000_000u64,"io_stat":"8:0 rbytes=100 wbytes=50 rios=3 wios=2\n"});
    let mut after = before.clone();
    after["observed_at_ns"] = json!(3_000_000_000u64);
    after["io_stat"] = json!("8:0 rbytes=300 wbytes=150 rios=7 wios=4\n");
    let mut evidence = json!({"before":{"dn":before},"after":{"dn":after}});
    assert_eq!(
        native_io(&evidence)?,
        json!({"dn":{"observed_s":2.0,"counter_deltas":{"rbytes":200,"wbytes":100,"rios":4,"wios":2},"per_second":{"rbytes":100.0,"wbytes":50.0,"rios":2.0,"wios":1.0}}})
    );
    evidence["after"]["dn"]["started_at"] = json!("restarted");
    assert!(
        native_io(&evidence)
            .unwrap_err()
            .to_string()
            .contains("epoch changed")
    );
    evidence["after"]["dn"]["started_at"] = json!("first");
    evidence["after"]["dn"]["io_stat"] = json!("8:0 rbytes=1 wbytes=1 rios=1 wios=1\n");
    assert!(
        native_io(&evidence)
            .unwrap_err()
            .to_string()
            .contains("counters decreased")
    );
    Ok(())
}

#[test]
fn historical_resource_resets_keep_original_arithmetic_without_new_qualification() -> Result<()> {
    let root = fixture("resources")?;
    let path = root.join("resources-test.jsonl");
    let mut records = vec![json!({"type":"environment","command":["make","up-case"]})];
    for (second, cpu, memory, rx) in [
        (0, 10_000_000_000u64, 100u64, 100u64),
        (1, 12_000_000_000, 300, 150),
        (2, 1_000_000_000, 200, 10),
    ] {
        records.push(json!({"type":"resources","actors":[{"id":"id","names":["/owned"],"counters":{"read":format!("2026-11-29T00:00:0{second}.123456789Z"),"cpu_stats":{"cpu_usage":{"total_usage":cpu}},"memory_stats":{"usage":memory},"networks":{"eth0":{"rx_bytes":rx,"tx_bytes":0}}}}]}));
    }
    let text = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(path.clone(), text)?;
    let report = resource_report(&path)?;
    let actor = &report["actors"][0];
    assert_eq!(report["sampled_aggregate_memory_peak_bytes"], 300);
    assert_eq!(actor["samples"], 3);
    assert_eq!(actor["observed_s"], 2.0);
    assert_eq!(actor["sampled_mean_memory_bytes"], 200.0);
    assert_eq!(actor["counter_deltas"]["cpu_core_s"], 3.0);
    assert_eq!(actor["counter_deltas"]["network_rx_bytes"], 60);
    assert_eq!(actor["counter_resets"], 2);
    assert_eq!(actor["cpu_utilization_pct_one_core_average"], 150.0);
    assert_eq!(actor["cpu_utilization_pct_one_core_min"], 200.0);
    assert_eq!(actor["cpu_utilization_pct_one_core_max"], 200.0);
    Ok(())
}

#[test]
fn retained_cohort_matches_every_published_historical_field_read_only() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("No example parent")?;
    // Clean checkouts have the compact report but not ignored raw captures.
    // This is unavailable replay evidence, never an inferred live success.
    if matching(&root.join("results"), "native-verification-io-", ".json")?.is_empty() {
        eprintln!(
            "Historical raw Ozone cohort unavailable; no numeric replay or deployment qualification claimed"
        );
        return Ok(());
    }
    let path = root.join("reports/QUALIFICATION.json");
    let original = fs::read(&path)?;
    replay(root)?;
    let report = curate(root)?;
    let historical: Value = serde_json::from_slice(&original)?;
    assert_eq!(
        report["built_source_sha256"],
        historical["built_source_sha256"]
    );
    assert!(
        report["cases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["status"]["passed"] == false)
    );
    assert_eq!(
        report["native_controller_replay"]["historical_resource_epochs_qualified"],
        false
    );
    assert_eq!(
        report["native_controller_replay"]["historical_source_verified_against_current_build"],
        false
    );
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}
