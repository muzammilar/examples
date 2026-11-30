use super::*;

fn fixture() -> Result<PathBuf> {
    let root = state::test_directory("pinot-report")?;
    fs::create_dir_all(root.join("results/cases"))?;
    Ok(root)
}
fn events() -> Vec<Event> {
    let mut out = vec![];
    for id in 0..2u64 {
        let body = if id % 2 == 0 {
            "delivery-event-".repeat(18)
        } else {
            format!(
                "{:x}",
                Sha256::digest(format!("seed=20261128;order={id}").as_bytes())
            )
            .repeat(4)
        };
        for version in [1, 3, 2, 3] {
            out.push(Event {
                order_id: id,
                customer_id: id,
                version,
                cents: 1000 + id * 7,
                status: match version {
                    1 => "created",
                    2 => "shipping",
                    _ => "delivered",
                }
                .into(),
                body: body.clone(),
                time_ms: 1000 + u64::from(version),
            });
        }
    }
    out
}
fn write_journal(path: &Path, events: &[Event]) -> Result<()> {
    let mut out = fs::File::create(path)?;
    for (outcome, at_ns) in [("invoked", 1), ("ack", 2)] {
        writeln!(
            out,
            "{}",
            json!({"outcome":outcome,"at_ns":at_ns,"elapsed_ns":1,"events":events})
        )?;
    }
    out.sync_all()?;
    Ok(())
}
#[test]
fn go_field_order_and_zlib6_reference_byte_counts_are_preserved() -> Result<()> {
    let root = fixture()?;
    let path = root.join("producer.jsonl");
    write_journal(&path, &events())?;
    let proof = stream_journal(&path, &json!({"rows":2,"time_ms":1000}), Some((2, 3)))?;
    assert_eq!(proof["acknowledged_events"], 8);
    // Independently generated with Python json.dumps insertion order + zlib6.
    assert_eq!(proof["event_jsonl_bytes"], 2914);
    assert_eq!(proof["gzip6_bytes"], 254);
    assert_eq!(proof["outage_acknowledged_events"], 8);
    let encoded = events()
        .iter()
        .map(|e| Ok(String::from_utf8(serde_json::to_vec(e)?)? + "\n"))
        .collect::<Result<String>>()?;
    assert_eq!(
        format!("{:x}", Sha256::digest(encoded.as_bytes())),
        "2c258a2710fc0e783a184b64c42603090ca621c02d8b0bb0a4dc8cb5809e9027"
    );
    assert_eq!(
        stream_journal(&path, &json!({"rows":2,"time_ms":1000}), Some((0, 2)))?["outage_acknowledged_events"],
        0
    );
    Ok(())
}
#[test]
fn malformed_truncated_missing_or_unwitnessed_source_never_qualifies() -> Result<()> {
    let root = fixture()?;
    let path = root.join("producer.jsonl");
    let f = json!({"rows":2,"time_ms":1000});
    assert!(stream_journal(&path, &f, None).is_err());
    write_journal(&path, &events())?;
    let mut raw = fs::read(&path)?;
    raw.pop();
    fs::write(&path, raw)?;
    assert!(
        stream_journal(&path, &f, None)
            .unwrap_err()
            .to_string()
            .contains("Truncated")
    );
    let mut wrong = events();
    wrong[0].body = "wrong".into();
    write_journal(&path, &wrong)?;
    assert!(
        stream_journal(&path, &f, None)
            .unwrap_err()
            .to_string()
            .contains("body oracle")
    );
    let mut wrong = events();
    wrong.pop();
    write_journal(&path, &wrong)?;
    assert!(
        stream_journal(&path, &f, None)
            .unwrap_err()
            .to_string()
            .contains("Missing invoked or acknowledged")
    );
    let mut wrong = events();
    wrong.push(wrong[0].clone());
    write_journal(&path, &wrong)?;
    assert!(
        stream_journal(&path, &f, None)
            .unwrap_err()
            .to_string()
            .contains("Duplicate invoked")
    );
    fs::write(
        &path,
        format!(
            "{}\n",
            json!({"outcome":"ack","at_ns":1,"elapsed_ns":1,"events":events()})
        ),
    )?;
    assert!(
        stream_journal(&path, &f, None)
            .unwrap_err()
            .to_string()
            .contains("preceding unique source intent")
    );
    Ok(())
}
#[test]
fn case_identity_cannot_shadow_archived_witnesses() -> Result<()> {
    let root = fixture()?;
    for p in [
        root.join("results/cases/1"),
        root.join("results/retired/old/cases/1"),
    ] {
        fs::create_dir_all(&p)?;
        fs::write(p.join("fixture.json"), b"{}")?;
    }
    assert!(
        cases(&root.join("results"))
            .unwrap_err()
            .to_string()
            .contains("Duplicate")
    );
    Ok(())
}
#[test]
fn parity_gate_rejects_missing_source_count_status_and_order_changes() {
    assert!(
        compare(
            &json!({"cases":[{"run":"old","acks":8}]}),
            &json!({"cases":[]}),
            ""
        )
        .is_err()
    );
    assert!(
        compare(
            &json!(9007199254740993u64),
            &json!(9007199254740992.0),
            "count"
        )
        .is_err()
    );
    assert!(compare(&json!(8), &json!(9), "acks").is_err());
    assert!(compare(&json!(8), &json!(8.0), "acks").is_err());
    assert!(compare(&json!(true), &json!(false), "passed").is_err());
    assert!(compare(&json!("old-image"), &json!("new-image"), "image").is_err());
    assert!(compare(&json!([1, 2]), &json!([2, 1]), "events").is_err());
    assert!(
        compare(
            &json!(1.0),
            &json!(f64::from_bits(1.0f64.to_bits() + 4)),
            "rate"
        )
        .is_ok()
    );
    assert!(
        compare(
            &json!(1.0),
            &json!(f64::from_bits(1.0f64.to_bits() + 5)),
            "rate"
        )
        .is_err()
    );
    assert!(compare(&json!(1.0), &json!(1.01), "rate").is_err());
}

#[test]
fn historical_sample_types_stay_float_metrics_and_integer_counts() {
    let result = summary(&[200.0, 200.0]);
    assert!(result["samples"].is_u64());
    for metric in ["min", "max", "mean"] {
        assert!(result[metric].is_f64());
    }
}
#[test]
fn paged_sweeps_count_broker_attempts_and_separate_legacy_queries() -> Result<()> {
    let root = fixture()?;
    let path = root.join("reader.jsonl");
    fs::write(
        &path,
        concat!(
            "{\"result\":\"ok\",\"lagging_entities\":7}\n",
            "{\"result\":\"ok\",\"lagging_entities\":2,\"readback_method\":\"primary-key-range-sweep\",\"broker_requests\":3,\"readback_pages\":3}\n",
            "{\"result\":\"fail\",\"readback_method\":\"primary-key-range-sweep\",\"broker_requests\":2,\"readback_pages\":1}\n",
        ),
    )?;
    assert_eq!(
        reader_summary(&path)?,
        json!({"by_readback_method":{
            "historical-single-query":{"queries":1,"broker_requests":1,"fail":0,"max_lagging_entities":7},
            "primary-key-range-sweep":{"sweeps":2,"broker_requests":5,"fail":1,"max_lagging_entities":2}
        }})
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
fn reader_failures_and_native_network_resets_remain_negative_observations() -> Result<()> {
    let root = fixture()?;
    let path = root.join("reader.jsonl");
    fs::write(
        &path,
        "{\"result\":\"ok\",\"lagging_entities\":3}\n{\"result\":\"fail\"}\n",
    )?;
    assert_eq!(
        reader_summary(&path)?,
        json!({"queries":2,"fail":1,"max_lagging_entities":3})
    );
    let path = root.join("resources.jsonl");
    let mut file = fs::File::create(&path)?;
    for (second, bytes) in [(0, 100), (1, 50)] {
        writeln!(
            file,
            "{}",
            json!({"pods":[{"podRef":{"uid":"z","name":"first"},"containers":[{"name":"main","cpu":{"usageNanoCores":100},"memory":{"usageBytes":200}}],"network":{"time":format!("2026-11-29T00:00:0{second}Z"),"name":"eth0","rxBytes":bytes,"txBytes":100}}]})
        )?;
    }
    file.sync_all()?;
    let result = sampled(&path)?;
    assert!(result["network"][0].get("unavailable").is_some());
    assert!(result["network"][0].get("byte_deltas").is_none());
    Ok(())
}
#[test]
fn control_cases_do_not_enter_historical_matrix() -> Result<()> {
    let ordinary = json!({"run":"ordinary","kind":"healthy","rows":2,"batch_entities":1,"producer":{"acknowledged_events":8,"duration_s_including_gate":2.0}});
    let controls = BTreeSet::from(["control".to_owned()]);
    let mut control = ordinary.clone();
    control["run"] = json!("control");
    assert_eq!(
        matrix(&[ordinary.clone(), control], &controls)?,
        matrix(&[ordinary], &controls)?
    );
    Ok(())
}
#[test]
fn native_trial_and_case_namespaces_are_not_historical_inputs() -> Result<()> {
    let root = fixture()?;
    let results = root.join("results");
    fs::write(results.join("trial-old.json"), b"{}")?;
    fs::write(results.join("native-trial-diagnostic.json"), b"{}")?;
    let case = results.join("native-state/cases/diagnostic");
    fs::create_dir_all(&case)?;
    fs::write(case.join("fixture.json"), b"{}")?;
    assert_eq!(
        matching(&results, "trial-", ".json")?,
        vec![results.join("trial-old.json")]
    );
    assert!(cases(&results)?.is_empty());
    Ok(())
}

fn source_case(case: &Path) -> Result<()> {
    fs::create_dir_all(case)?;
    let write = |name: &str, value: Value| -> Result<()> {
        fs::write(case.join(name), serde_json::to_vec(&value)?)?;
        Ok(())
    };
    write(
        "fixture.json",
        json!({"run":"1","rows":2,"table":"deliveries_1","topic":"deliveries-1","time_ms":1000}),
    )?;
    write_journal(&case.join("producer.jsonl"), &events())?;
    write(
        "producer-done.json",
        json!({"acknowledged_events":8,"entities":2,"batch_entities":1,"inter_batch_pause_ms":0,"duration_s_including_gate":2.0}),
    )?;
    write(
        "case-status.json",
        json!({"passed":true,"kind":"healthy","rows":2,"batch_entities":1}),
    )?;
    write("controller-outcome.json", json!({"action_passed":true}))?;
    write(
        "verify-1.json",
        json!({"passed":true,"entities":2,"stored":2,"missing":0,"mismatch":0}),
    )?;
    fs::write(
        case.join("live-reader.jsonl"),
        b"{\"result\":\"ok\",\"lagging_entities\":0}\n",
    )?;
    Ok(())
}
fn native_only_fixture() -> Result<PathBuf> {
    let root = state::test_directory("pinot-native-only-report")?;
    let results = root.join("results");
    fs::create_dir_all(&results)?;
    fs::create_dir(root.join("reports"))?;
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        b"{\"historical\":true}",
    )?;
    let write = |name: &str, value: Value| -> Result<()> {
        fs::write(results.join(name), serde_json::to_vec(&value)?)?;
        Ok(())
    };
    write("native-owner.json", json!({"generation":"native"}))?;
    write(
        "native-case-inventory.json",
        json!({"generation":"native","cases":{"1":{"kind":"healthy","rows":2,"batch_entities":1}}}),
    )?;
    let case = results.join("native-state/cases/1");
    source_case(&case)?;
    crate::history::seal_case(&case)?;
    write(
        "native-trial-1.json",
        json!({"run":"1","rows":2,"batch_entities":1,"before":{"actors":{}},"after":{"actors":{}}}),
    )?;
    write("native-environment-1.json", json!({"diagnostic_only":true}))?;
    fs::write(results.join("native-resources-1.jsonl"), b"{\"pods\":[]}\n")?;
    Ok(root)
}
#[test]
fn native_only_reports_reference_historical_bytes_without_claiming_replay() -> Result<()> {
    let root = native_only_fixture()?;
    let old = fs::read(root.join("reports/QUALIFICATION.json"))?;
    assert!(!legacy_footprints(&root)?);
    let output = publication_payload(&root)?;
    assert_eq!(output["historical_evidence"]["raw_replayed"], false);
    assert_eq!(
        output["historical_evidence"]["historical_parity_established"],
        false
    );
    assert_eq!(
        output["historical_evidence"]["report_sha256"],
        state::hash_file(&root.join("reports/QUALIFICATION.json"))?
    );
    assert!(output.get("trials").is_none());
    assert!(output.get("workload_build").is_none());
    assert_eq!(
        output["native_runs"]["generations"][0]["complete_native_body_evidence"],
        true
    );
    assert!(
        replay(&root)
            .unwrap_err()
            .to_string()
            .contains("Historical raw evidence unavailable")
    );
    publish(&root)?;
    assert!(root.join("results/native-report.json").is_file());
    assert!(!root.join("reports/NATIVE_QUALIFICATION.json").exists());
    assert_eq!(fs::read(root.join("reports/QUALIFICATION.json"))?, old);
    Ok(())
}
#[test]
fn partial_legacy_footprints_never_select_native_only_mode() -> Result<()> {
    for name in [
        "cases",
        "retired",
        "trial-partial.json",
        "resources-partial.jsonl",
        "workload-image.json",
    ] {
        let root = native_only_fixture()?;
        let path = root.join("results").join(name);
        if name.contains('.') {
            fs::write(path, b"{}\n")?;
        } else {
            fs::create_dir(path)?;
        }
        assert!(legacy_footprints(&root)?);
        assert!(publication_payload(&root).is_err(), "{name}");
    }
    Ok(())
}
#[test]
fn no_source_or_incomplete_native_source_does_not_qualify() -> Result<()> {
    let root = state::test_directory("pinot-empty-report")?;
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
    fs::remove_file(root.join("results/native-state/cases/1/source-seal.json"))?;
    assert!(publication_payload(&root).is_err());
    Ok(())
}
fn historical_publication_fixture() -> Result<PathBuf> {
    let root = fixture()?;
    fs::create_dir(root.join("reports"))?;
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        b"{\"workload_build\":{\"source_sha256\":\"historical\"}}",
    )?;
    source_case(&root.join("results/cases/1"))?;
    fs::write(
        root.join("results/trial-1.json"),
        serde_json::to_vec(
            &json!({"run":"1","kind":"healthy","rows":2,"batch_entities":1,"before":{"at_ns":1,"actors":{}},"after":{"at_ns":2,"actors":{}}}),
        )?,
    )?;
    fs::write(root.join("results/resources-1.jsonl"), b"{\"pods\":[]}\n")?;
    let mut original = curate(&root)?;
    original
        .as_object_mut()
        .unwrap()
        .remove("historical_replay");
    fs::write(
        root.join("reports/QUALIFICATION.json"),
        serde_json::to_vec(&original)?,
    )?;
    fs::write(
        root.join("results/native-report.json"),
        b"prior complete publication",
    )?;
    Ok(root)
}
#[test]
fn missing_historical_case_or_source_journal_blocks_report_replacement() -> Result<()> {
    for missing_case in [true, false] {
        let root = historical_publication_fixture()?;
        if missing_case {
            fs::rename(root.join("results/cases/1"), root.join("retained-case"))?;
        } else {
            fs::rename(
                root.join("results/cases/1/producer.jsonl"),
                root.join("retained-producer.jsonl"),
            )?;
        }
        assert!(publish(&root).is_err());
        assert_eq!(
            fs::read(root.join("results/native-report.json"))?,
            b"prior complete publication"
        );
    }
    Ok(())
}

#[test]
fn complete_declared_historical_cohort_still_passes_strict_gate() -> Result<()> {
    let root = historical_publication_fixture()?;
    let output = publication_payload(&root)?;
    assert_eq!(output["trials"].as_array().unwrap().len(), 1);
    assert_eq!(output["trials"][0]["producer"]["acknowledged_events"], 8);
    assert!(output.get("historical_evidence").is_none());
    Ok(())
}

#[test]
#[ignore = "Opt-in once: streams approximately 1.2 GiB of immutable historical producer witnesses"]
fn historical_full_streaming_replay_preserves_all_twelve_trials() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("Example parent")?;
    let path = root.join("reports/QUALIFICATION.json");
    let original = fs::read(&path)?;
    let output = curate(root)?;
    gate(root, &output)?;
    let trials = array(&output["trials"])?;
    assert_eq!(trials.len(), 12);
    assert_eq!(
        trials
            .iter()
            .map(|t| number(&t["producer"]["acknowledged_events"]))
            .collect::<Result<Vec<_>>>()?
            .iter()
            .sum::<u64>(),
        1_704_000
    );
    let outage = &output["historical_replay"]["worker_loss_outcomes"][0];
    assert_eq!(outage["replayed_acknowledged_events"], 399488);
    assert_eq!(
        trials
            .iter()
            .find(|t| t["kind"] == "worker-loss")
            .ok_or("Missing historical outage")?["live_reader"]["fail"],
        4
    );
    assert_eq!(fs::read(path)?, original);
    Ok(())
}
