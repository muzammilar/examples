use anyhow::Result;
use serde_json::{json, Value};
use slatedb_kubernetes_controller::{
    evidence::*, lifecycle, metrics, pods::*, process::Native, report,
};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    thread,
    time::Duration,
};
fn fixture() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}
#[test]
fn identical_worker_manifests_must_match_current_tracked_build_inputs() -> Result<()> {
    let root = fixture();
    let example = root.path().join("kubernetes-application");
    let workload = root.path().join("writer-fencing/kv-workload");
    directory(&example)?;
    directory(&workload.join("src"))?;
    symlink(&workload, example.join("kv-workload"))?;
    let files = [
        "Cargo.toml",
        "Cargo.lock",
        "Dockerfile",
        ".dockerignore",
        "src/a.rs",
        "src/z.rs",
    ];
    let mut runtime = String::new();
    for name in files {
        fs::write(workload.join(name), name.as_bytes())?;
        runtime.push_str(&format!("{}  {name}\n", hash(name.as_bytes())));
    }
    assert_eq!(require_workload_source(&example, &runtime)?, hash(&runtime));
    // Both workers can agree on yesterday's image. That agreement must not
    // reattribute a run to today's source or permit new input to start.
    fs::write(workload.join("src/a.rs"), "changed application source")?;
    for worker in [WORKER, SECOND] {
        let error = require_workload_source(&example, &runtime).unwrap_err();
        assert!(
            error.to_string().contains("differs from local"),
            "{worker}: {error}"
        );
    }
    fs::write(workload.join("src/a.rs"), "src/a.rs")?;
    assert!(require_workload_source(&example, &(runtime.clone() + "extra input\n")).is_err());
    fs::write(workload.join("src/new.rs"), "new module")?;
    assert!(require_workload_source(&example, &runtime).is_err());
    Ok(())
}
#[test]
fn stale_controller_refuses_changed_included_workload_limits() -> Result<()> {
    let root = fixture();
    let current = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let copy = root.path().join("kubernetes-application");
    let workload = root.path().join("writer-fencing/kv-workload");
    let manifest = source_manifest(current)?;
    for name in manifest["controller"].as_object().unwrap().keys() {
        if name.starts_with("../") {
            continue;
        }
        let destination = copy.join("deployment-controller").join(name);
        directory(destination.parent().unwrap())?;
        fs::copy(
            current.join("deployment-controller").join(name),
            destination,
        )?;
    }
    for (field, inputs) in [
        ("config", &manifest["config"]),
        ("deploy", &manifest["deploy"]),
        ("kv-workload/src", &manifest["workload"]["src"]),
    ] {
        for name in inputs.as_object().unwrap().keys() {
            let destination = if field == "kv-workload/src" {
                workload.join("src").join(name)
            } else {
                copy.join(field).join(name)
            };
            directory(destination.parent().unwrap())?;
            fs::copy(current.join(field).join(name), destination)?;
        }
    }
    for name in ["Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"] {
        fs::copy(current.join("kv-workload").join(name), workload.join(name))?;
    }
    fs::copy(current.join("Makefile"), copy.join("Makefile"))?;
    symlink(&workload, copy.join("kv-workload"))?;
    assert_eq!(source_manifest(&copy)?, manifest);
    fs::write(workload.join("src/limits.rs"), "// changed after compile\n")?;
    assert!(source_manifest(&copy)
        .unwrap_err()
        .to_string()
        .contains("differs from compiled binary"));
    Ok(())
}
fn write(path: &Path, value: &Value) {
    directory(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
fn corpus(root: &Path, name: &str, kind: &str) {
    let case = root.join("cases").join(name);
    write(&case.join("fixture.json"), &json!({"run":name,"rows":1}));
    if kind == "prerequisite" {
        write(&case.join("storage-contract.json"), &json!({"passed":true}));
        return;
    }
    fs::write(case.join("a.jsonl"), actor_journal("a")).unwrap();
    write(
        &case.join("case-status.json"),
        &json!({"passed":true,"kind":kind,"a_acknowledged":1,"b_acknowledged":if kind=="fencing"{1}else{0}}),
    );
    if kind == "fencing" {
        write(
            &case.join("fenced-a.json"),
            &json!({"native_kind":"Closed(Fenced)"}),
        );
        fs::write(case.join("b.jsonl"), actor_journal("b")).unwrap();
    }
}
fn prerequisites(root: &Path) {
    corpus(root, "run-1", "prerequisite");
    corpus(root, "run-2", "healthy");
}
fn epoch(at: u64, id: &str, restarts: u64) -> Value {
    let epoch = json!({"pod_uid":"pod","container_id":id,"started_at":"2026-11-29T00:00:00Z","restart_count":restarts});
    json!({"at_ns":at,"counter_epoch":epoch,"counter_epoch_after_capture":epoch,"cpu.stat":"usage_usec 100\n","io.stat":"254:0 rbytes=0 wbytes=1024 rios=0 wios=1\n"})
}
#[test]
fn missing_original_journal_blocks_all_cases_before_verification() {
    let root = fixture();
    prerequisites(root.path());
    corpus(root.path(), "run-3", "healthy");
    fs::remove_file(root.path().join("cases/run-2/a.jsonl")).unwrap();
    assert!(require_cases(root.path())
        .unwrap_err()
        .to_string()
        .contains("writer-a"));
}
#[test]
fn missing_whole_declared_case_is_not_empty_population() {
    let root = fixture();
    prerequisites(root.path());
    receipt_case(root.path(), "run-2", "control").unwrap();
    fs::rename(
        root.path().join("cases/run-2"),
        root.path().join("retained-case"),
    )
    .unwrap();
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn missing_successor_journal_is_rejected() {
    let root = fixture();
    prerequisites(root.path());
    corpus(root.path(), "run-3", "fencing");
    fs::remove_file(root.path().join("cases/run-3/b.jsonl")).unwrap();
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn storage_prerequisite_must_survive() {
    let root = fixture();
    prerequisites(root.path());
    fs::remove_file(root.path().join("cases/run-1/storage-contract.json")).unwrap();
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn failed_native_case_cannot_be_requalified() {
    let root = fixture();
    prerequisites(root.path());
    write(
        &root.path().join("cases/run-2/case-status.json"),
        &json!({"passed":false}),
    );
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn passed_native_finalization_does_not_hide_controller_failure() {
    let root = fixture();
    prerequisites(root.path());
    write(
        &root.path().join("failure-run-2.json"),
        &json!({"run":"run-2","error":"stats failed after finalize"}),
    );
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn incomplete_fixture_blocks_qualification() {
    let root = fixture();
    prerequisites(root.path());
    let case = root.path().join("cases/run-3");
    write(&case.join("fixture.json"), &json!({"run":"run-3"}));
    fs::write(case.join("a.jsonl"), "").unwrap();
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn pre_input_failure_is_preserved_but_not_counted() {
    let root = fixture();
    prerequisites(root.path());
    let case = root.path().join("cases/run-3");
    write(&case.join("fixture.json"), &json!({"run":"run-3"}));
    fs::write(case.join("a.jsonl"), "").unwrap();
    write(
        &case.join("case-status.json"),
        &json!({"passed":false,"pre_input_failure":true}),
    );
    assert_eq!(require_cases(root.path()).unwrap(), vec!["run-2"]);
}
#[test]
fn pre_input_classification_cannot_discard_invoked_data() {
    let root = fixture();
    prerequisites(root.path());
    corpus(root.path(), "run-3", "healthy");
    write(
        &root.path().join("cases/run-3/case-status.json"),
        &json!({"passed":false,"pre_input_failure":true}),
    );
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn symlinked_build_parent_preserves_foreign_tree() {
    let root = fixture();
    let foreign = fixture();
    let lab = root.path().join("lab");
    directory(&lab).unwrap();
    directory(&foreign.path().join("kv-workload")).unwrap();
    fs::write(foreign.path().join("kv-workload/sentinel"), "preserve").unwrap();
    symlink(foreign.path(), lab.join(".build")).unwrap();
    assert!(prepare(&lab).is_err());
    assert_eq!(
        fs::read_to_string(foreign.path().join("kv-workload/sentinel")).unwrap(),
        "preserve"
    );
}
#[test]
fn final_build_symlink_cannot_delete_tracked_source() {
    let root = fixture();
    let lab = root.path().join("kubernetes-application");
    let source = root.path().join("writer-fencing/kv-workload");
    directory(&lab.join(".build")).unwrap();
    directory(&source).unwrap();
    fs::write(source.join("sentinel"), "preserve").unwrap();
    symlink(&source, lab.join("kv-workload")).unwrap();
    symlink(&source, lab.join(".build/kv-workload")).unwrap();
    assert!(prepare(&lab).is_err());
    assert_eq!(
        fs::read_to_string(source.join("sentinel")).unwrap(),
        "preserve"
    );
}
#[test]
fn preparation_materializes_only_owned_regular_files() {
    let root = fixture();
    let lab = root.path().join("kubernetes-application");
    let source = root.path().join("writer-fencing/kv-workload");
    directory(&lab).unwrap();
    directory(&source.join("src")).unwrap();
    fs::write(source.join("src/main.rs"), "fn main() {}\n").unwrap();
    symlink(&source, lab.join("kv-workload")).unwrap();
    prepare(&lab).unwrap();
    let generated = lab.join(".build/kv-workload/src/main.rs");
    assert!(fs::symlink_metadata(&generated)
        .unwrap()
        .file_type()
        .is_file());
    assert_eq!(
        fs::read(generated).unwrap(),
        fs::read(source.join("src/main.rs")).unwrap()
    );
}
#[test]
fn witness_digest_detects_changed_body() {
    let root = fixture();
    prerequisites(root.path());
    let before = source_digest(&root.path().join("cases")).unwrap();
    fs::write(root.path().join("cases/run-2/a.jsonl"), "changed").unwrap();
    assert_ne!(before, source_digest(&root.path().join("cases")).unwrap());
}
#[test]
fn native_restart_cannot_fake_positive_counter_delta() {
    let a = epoch(1_000_000_000, "old", 0);
    let mut b = epoch(2_000_000_000, "new", 1);
    b["cpu.stat"] = json!("usage_usec 1000\n");
    let result = metrics::backend_deltas(&a, &b).unwrap();
    assert_eq!(result["counter_epoch_verified"], false);
    assert!(result.get("counters").is_none());
}
#[test]
fn historical_epoch_is_never_manufactured() {
    let mut a = epoch(1_000_000_000, "old", 0);
    let mut b = epoch(2_000_000_000, "old", 0);
    a.as_object_mut().unwrap().remove("counter_epoch");
    b.as_object_mut().unwrap().remove("counter_epoch");
    assert!(metrics::backend_deltas(&a, &b).unwrap()["unavailable"]
        .as_str()
        .unwrap()
        .contains("historical"));
}
#[test]
fn verified_epoch_allows_real_deltas() {
    let a = epoch(1_000_000_000, "old", 0);
    let mut b = epoch(3_000_000_000, "old", 0);
    b["cpu.stat"] = json!("usage_usec 500\n");
    b["io.stat"] = json!("254:0 rbytes=0 wbytes=8192 rios=0 wios=8\n");
    let result = metrics::backend_deltas(&a, &b).unwrap();
    assert_eq!(result["counters"]["cpu.stat"]["usage_usec"], 400);
    assert_eq!(result["io_per_s"]["254:0"]["wbytes"], 3584.0);
}
#[test]
fn restart_inside_snapshot_is_unavailable() {
    let a = epoch(1_000_000_000, "old", 0);
    let mut b = epoch(2_000_000_000, "old", 0);
    b["counter_epoch_after_capture"]["restart_count"] = json!(1);
    assert!(metrics::backend_deltas(&a, &b)
        .unwrap()
        .get("unavailable")
        .is_some());
}
#[test]
fn stacked_devices_are_not_summed() {
    let mut a = epoch(1_000_000_000, "old", 0);
    let mut b = epoch(3_000_000_000, "old", 0);
    a["io.stat"] =
        json!("254:0 rbytes=0 wbytes=1024 rios=0 wios=1\n8:0 rbytes=0 wbytes=1024 rios=0 wios=1\n");
    b["io.stat"] =
        json!("254:0 rbytes=0 wbytes=8192 rios=0 wios=8\n8:0 rbytes=0 wbytes=8192 rios=0 wios=8\n");
    let result = metrics::backend_deltas(&a, &b).unwrap();
    assert_eq!(result["io_per_s"].as_object().unwrap().len(), 2);
    assert!(result["io_per_s"].get("wbytes").is_none());
}
#[test]
fn changed_or_empty_counter_sets_remain_unavailable() {
    for (metric, text) in [
        ("cpu.stat", "other 500\n"),
        ("io.stat", "8:0 rbytes=0 wbytes=1024 rios=0 wios=1\n"),
        ("io.stat", "254:0 rbytes=0 wbytes=1024 rios=0\n"),
        ("io.stat", ""),
    ] {
        let a = epoch(1_000_000_000, "old", 0);
        let mut b = epoch(2_000_000_000, "old", 0);
        b[metric] = json!(text);
        assert!(metrics::backend_deltas(&a, &b).unwrap()["counters"][metric]
            .get("unavailable")
            .is_some());
    }
}
#[test]
fn malformed_duplicate_and_negative_counters_fail() {
    assert!(metrics::counters("usage_usec 1\nusage_usec 2\n").is_err());
    assert!(metrics::counters("usage_usec -1\n").is_err());
    assert!(metrics::io("8:0 rbytes=1 rbytes=2\n").is_err());
    assert!(metrics::io("8:0 rbytes=-1\n").is_err());
}
fn matrix_trial(run: &str, source: Value, lifecycle: &str) -> Value {
    let environment = if source.is_null() {
        Value::Null
    } else {
        json!("0".repeat(64))
    };
    json!({"run":run,"kind":"healthy","rows":1000,"batch":128,"backend_args":["-volume.max=48"],"backend_pod_uid":"backend-uid","benchmark_environment_sha256":environment,"correctness":{"passed":true,"a_acknowledged":1000},"writer-a":{"acknowledged_keys":1000,"duration_s":2.0},"workload_source_manifest_sha256":source,"evidence_lifecycle":lifecycle})
}
#[test]
fn plausible_but_out_of_range_witness_key_cannot_replace_an_expected_row() {
    let root = fixture();
    prerequisites(root.path());
    let case = root.path().join("cases/run-2");
    let journal = case.join("a.jsonl");
    fs::write(
        &journal,
        actor_journal("a").replace("0000000000000000", "0000000000000001"),
    )
    .unwrap();
    assert!(verify_stopped_case(&case)
        .unwrap_err()
        .to_string()
        .contains("Invalid witness key"));
    assert!(require_cases(root.path()).is_err());
}
#[test]
fn matrix_writer_count_must_equal_the_verified_source_count() {
    let mut trial = matrix_trial("run-1", json!("a".repeat(64)), "active");
    trial["writer-a"]["acknowledged_keys"] = json!(1001);
    assert!(report::matrix(&[trial])
        .unwrap_err()
        .to_string()
        .contains("differs from verified source ACKs"));
}
#[test]
fn matrix_separates_distinct_environments_and_isolates_missing_evidence() {
    let make = |name| matrix_trial(name, json!("a".repeat(64)), "active");
    let mut changed_budget = make("budget");
    changed_budget["benchmark_environment_sha256"] = json!("1".repeat(64));
    let mut replacement = make("backend");
    replacement["backend_pod_uid"] = json!("another-backend");
    let mut unavailable_a = make("unrecorded-a");
    unavailable_a["benchmark_environment_sha256"] = Value::Null;
    let mut unavailable_b = unavailable_a.clone();
    unavailable_b["run"] = json!("unrecorded-b");
    let mut changed_during_trial = make("interrupted");
    changed_during_trial["before"]["counter_epoch"] = json!({"pod_uid":"original"});
    changed_during_trial["after"]["counter_epoch"] = json!({"pod_uid":"replacement"});
    changed_during_trial["backend_deltas"]["counter_epoch_verified"] = json!(false);
    let mut invalid_environment = make("invalid");
    invalid_environment["benchmark_environment_error"] = json!("Backend identity changed");
    let rows = report::matrix(&[
        make("matched-a"),
        make("matched-b"),
        changed_budget,
        replacement,
        unavailable_a,
        unavailable_b,
        changed_during_trial,
        invalid_environment,
    ])
    .unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows.iter()
            .filter(|row| row["environment_identity"] == "isolated-unavailable")
            .count(),
        2
    );
    let matched = rows.iter().find(|row| row["repeats"] == 2).unwrap();
    assert_eq!(matched["runs"], json!(["matched-a", "matched-b"]));
}
#[test]
fn distinct_source_revisions_and_unknown_lifecycles_are_separate() {
    let rows = vec![
        matrix_trial("a1", json!("a".repeat(64)), "active"),
        matrix_trial("a2", json!("a".repeat(64)), "active"),
        matrix_trial("b1", json!("b".repeat(64)), "active"),
        matrix_trial("old1", Value::Null, "retired/1"),
        matrix_trial("old2", Value::Null, "retired/2"),
    ];
    let result = report::matrix(&rows).unwrap();
    assert_eq!(result.as_array().unwrap().len(), 4);
    assert_eq!(
        result
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["repeats"] == 2)
            .count(),
        1
    );
}
#[test]
fn controller_failure_is_excluded_from_performance_matrix() {
    let mut trial = matrix_trial("a1", json!("a".repeat(64)), "active");
    trial["controller_complete"] = json!(false);
    assert!(report::matrix(&[trial])
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
}
#[test]
fn duplicate_case_ids_cannot_shadow_historical_evidence() {
    let root = fixture();
    for folder in ["cases", "retired/1/cases"] {
        write(
            &root.path().join(folder).join("run-1/fixture.json"),
            &json!({}),
        );
    }
    assert!(report::cases(root.path()).is_err());
}
#[test]
fn aliased_case_directory_is_rejected() {
    let root = fixture();
    write(
        &root.path().join("retired/1/cases/run-1/fixture.json"),
        &json!({}),
    );
    directory(&root.path().join("cases")).unwrap();
    symlink(
        root.path().join("retired/1/cases/run-1"),
        root.path().join("cases/alias"),
    )
    .unwrap();
    assert!(report::cases(root.path()).is_err());
}
#[test]
fn pending_teardown_blocks_workload_entrypoints() {
    let root = fixture();
    for receipt in [
        "teardown-intent.json",
        "destroy-intent.json",
        "verified-down",
    ] {
        fs::write(root.path().join(receipt), "pending").unwrap();
        for action in [
            "kind-up",
            "up",
            "test",
            "benchmark",
            "smoke",
            "failover",
            "backend-restart",
            "reconcile-pre-input",
        ] {
            assert!(lifecycle::require_active(root.path(), action).is_err());
        }
        for action in ["down", "kind-down", "status", "report"] {
            lifecycle::require_active(root.path(), action).unwrap();
        }
        fs::remove_file(root.path().join(receipt)).unwrap();
    }
}
#[test]
fn advisory_lock_refuses_second_owner_and_releases_on_drop() {
    let root = fixture();
    let lock = Lock::acquire(root.path()).unwrap();
    assert!(Lock::acquire(root.path()).is_err());
    drop(lock);
    Lock::acquire(root.path()).unwrap();
}
#[test]
fn immutable_receipts_cannot_be_overwritten() {
    let root = fixture();
    let path = root.path().join("receipt");
    seal(&path, b"original").unwrap();
    seal(&path, b"original").unwrap();
    assert!(seal(&path, b"changed").is_err());
    assert_eq!(read(&path).unwrap(), b"original");
}
#[test]
fn process_timeout_fences_descendant_effects() {
    let root = fixture();
    let mut native = Native::new(root.path().to_owned()).unwrap();
    let sentinel = root.path().join("escaped");
    native
        .env
        .insert("SENTINEL".into(), sentinel.to_string_lossy().into_owned());
    assert!(native
        .output(
            &["/bin/sh", "-c", "(sleep 2; touch \"$SENTINEL\") & sleep 20"],
            "",
            Duration::from_millis(100)
        )
        .is_err());
    thread::sleep(Duration::from_millis(2200));
    assert!(!sentinel.exists());
}
#[test]
fn normal_exit_fences_descendant_effects() {
    let root = fixture();
    let mut native = Native::new(root.path().to_owned()).unwrap();
    let sentinel = root.path().join("escaped");
    native
        .env
        .insert("SENTINEL".into(), sentinel.to_string_lossy().into_owned());
    native
        .output(
            &["/bin/sh", "-c", "(sleep 1; touch \"$SENTINEL\") & exit 0"],
            "",
            Duration::from_secs(3),
        )
        .unwrap();
    thread::sleep(Duration::from_millis(1200));
    assert!(!sentinel.exists());
}
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn fake_lab(root: &Path, answers: &[(&str, &str)]) -> Lab {
    let mut lab = Lab::new(root.to_owned()).unwrap();
    lab.endpoint = "unix:///offline-fixture.sock".into();
    let bin = root.join("fake-bin");
    directory(&bin).unwrap();
    let mut script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\ncase \"$*\" in\n",
        shell_quote(root.join("calls").to_str().unwrap())
    );
    for (args, output) in answers {
        script += &format!(
            "{}) printf '%s' {};;\n",
            shell_quote(args),
            shell_quote(output)
        );
    }
    script += "*) echo 'Unexpected fake command' >&2; exit 1;;\nesac\n";
    for name in ["docker", "kind"] {
        let path = bin.join(name);
        fs::write(&path, &script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    directory(&root.join(".build/bin")).unwrap();
    let kube = root.join(".build/bin/kubectl");
    fs::write(&kube, &script).unwrap();
    fs::set_permissions(kube, fs::Permissions::from_mode(0o755)).unwrap();
    lab.native
        .env
        .insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
    lab
}
#[test]
fn unknown_image_is_refused_before_any_native_command() {
    let root = fixture();
    let lab = fake_lab(root.path(), &[]);
    assert!(lab
        .import_image("unrelated/image:latest", &[WORKER])
        .is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn interrupted_bootstrap_blocks_blind_recreation_before_build() {
    let root = fixture();
    let lab = fake_lab(root.path(), &[]);
    write(
        &root.path().join("results/bootstrap-intent.json"),
        &json!({"cluster":CLUSTER}),
    );
    assert!(lifecycle::kind_up(&lab).is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn remote_docker_endpoint_is_rejected_without_native_calls() {
    let root = fixture();
    let mut lab = fake_lab(root.path(), &[]); // Test the pure constructor environment; never contact a daemon.
    lab.endpoint.clear();
    assert!(lab.kube(&["get", "pods"], "").is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn image_import_uses_native_platform_and_canonical_repository() -> Result<()> {
    for (arch, image, base) in [
        (
            "arm64",
            IMAGE,
            "docker.io/library/slatedb-kubernetes-workload",
        ),
        (
            "amd64",
            "chrislusf/seaweedfs:4.55@sha256:native-child",
            "docker.io/chrislusf/seaweedfs",
        ),
    ] {
        let root = fixture();
        let (lab, mut current) = stateful_lab(root.path());
        current["arch"] = json!(arch);
        update_state(&lab, &current);
        lab.import_image(image, &[WORKER, SECOND])?;
        let current = state(&lab);
        let imports = current["imports"].as_array().unwrap();
        assert_eq!(imports.len(), 2);
        let mut paths = std::collections::BTreeSet::new();
        for imported in imports {
            assert_eq!(imported["platform"], format!("linux/{arch}"));
            assert_eq!(imported["base"], base);
            let staging = imported["path"].as_str().unwrap();
            assert!(staging.starts_with("/var/lib/slatedb-application-import-"));
            assert!(paths.insert(staging.to_owned()));
            let local = root
                .path()
                .join("node-files")
                .join(imported["id"].as_str().unwrap())
                .join(staging.trim_start_matches('/'));
            assert!(!local.parent().unwrap().exists());
        }
        assert!(entries(&lab.root.join(".build"))?
            .iter()
            .all(|p| p.extension().is_none_or(|e| e != "tar")));
    }
    Ok(())
}
#[test]
fn archived_lifecycles_remain_visible() {
    let root = fixture();
    for generation in [1, 2] {
        write(
            &root.path().join(format!(
                "retired/{generation}/cases/run-{generation}/fixture.json"
            )),
            &json!({}),
        );
    }
    write(&root.path().join("cases/run-3/fixture.json"), &json!({}));
    assert_eq!(report::cases(root.path()).unwrap().len(), 3);
}

fn actor_journal(actor: &str) -> String {
    let item = json!({"key":format!("data/{actor}/0000000000000000"),"sha256":"a".repeat(64)});
    ["invoked", "ack"]
        .iter()
        .map(|outcome| {
            format!(
                "{}\n",
                json!({"actor":actor,"outcome":outcome,"items":[item]})
            )
        })
        .collect()
}

fn pending_destroy(root: &Path) -> (Lab, Value) {
    let label =
        format!("ps --all --filter label=io.x-k8s.kind.cluster={CLUSTER} --format {{{{.Names}}}}");
    let lab = fake_lab(root, &[(&label, ""), ("volume ls --format {{.Name}}", "")]);
    prerequisites(&lab.results);
    let proof = source_digest(&lab.results.join("cases")).unwrap();
    write(&lab.results.join("cluster-owner.json"), &json!({}));
    fs::write(lab.results.join("control-case"), "run-2").unwrap();
    fs::write(lab.results.join("verified-down"), &proof).unwrap();
    let mut intent = json!({"version":1,"cluster":CLUSTER,"context":CONTEXT,"root":lab.root,"endpoint":lab.endpoint,"kubeconfig":lab.kubeconfig(),"nodes":{},"volumes":{},"source_proof":proof,"archive":"12345","archive_members":["cases","cluster-owner.json","control-case","verified-down"]});
    for name in [
        "cases",
        "cluster-owner.json",
        "control-case",
        "verified-down",
    ] {
        intent["archive_member_proofs"][name] = if name == "cases" {
            json!({"tree_sha256":hash(serde_json::to_vec(&tree(&lab.results.join(name)).unwrap()).unwrap())})
        } else {
            json!({"sha256":file_hash(&lab.results.join(name)).unwrap()})
        };
    }
    write(&lab.results.join("destroy-intent.json"), &intent);
    (lab, intent)
}
#[test]
fn pending_destroy_finishes_without_kubernetes_api() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    lifecycle::destroy(&lab).unwrap();
    assert!(lab.results.join("cleanup-12345.json").exists());
    assert!(!lab.results.join("cases").exists());
    assert!(lab
        .results
        .join("retired/12345/cases/run-2/a.jsonl")
        .exists());
    let calls = fs::read_to_string(root.path().join("calls")).unwrap();
    assert!(!calls.contains("get namespace"));
}
#[test]
fn incomplete_legacy_destroy_refuses_before_any_native_command() -> Result<()> {
    let root = fixture();
    let (lab, mut intent) = pending_destroy(root.path());
    intent
        .as_object_mut()
        .unwrap()
        .remove("archive_member_proofs");
    write(&lab.results.join("destroy-intent.json"), &intent);
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("Incomplete legacy"));
    assert!(!root.path().join("calls").exists());
    assert!(!lab.results.join("retired/12345").exists());
    Ok(())
}
#[test]
fn completed_legacy_archive_remains_read_only_verifiable() -> Result<()> {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    lifecycle::destroy(&lab)?;
    let archive = lab.results.join("retired/12345");
    let mut legacy = load(&archive.join("destroy-intent.json"))?;
    legacy
        .as_object_mut()
        .unwrap()
        .remove("archive_member_proofs");
    write(&archive.join("destroy-intent.json"), &legacy);
    write(&archive.join("archive-owner.json"), &legacy);
    let retained = tree(&archive)?;
    lifecycle::destroy(&lab)?;
    assert_eq!(tree(&archive)?, retained);
    let calls = fs::read_to_string(root.path().join("calls"))?;
    assert!(!calls
        .lines()
        .any(|line| line.starts_with("delete") || line.contains(" rm ")));
    Ok(())
}
#[test]
fn missing_required_member_blocks_initial_nonempty_destruction() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab)?;
    fs::remove_file(lab.results.join("control-case"))?;
    let before = state(&lab);
    assert!(lifecycle::destroy(&lab).is_err());
    assert_eq!(state(&lab), before);
    let calls = text(&root.path().join("native-calls.jsonl"))?;
    assert!(!calls
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .any(|row| (row["tool"] == "kind" && row["args"][0] == "delete")
            || (row["tool"] == "docker" && row["args"][0] == "volume" && row["args"][1] == "rm")));
    assert!(!lab.results.join("destroy-intent.json").exists());
    Ok(())
}
#[test]
fn every_reserved_metadata_member_is_fenced_before_partial_destroy_retry() -> Result<()> {
    for member in [
        "control-case",
        "verified-down",
        "cluster-owner.json",
        "kubeconfig-identity.json",
        "teardown-intent.json",
        "case-receipts",
    ] {
        let root = fixture();
        let (lab, _) = stateful_lab(root.path());
        receipt_case(&lab.results, "run-2", "control")?;
        lifecycle::down(&lab)?;
        let mut value = state(&lab);
        value["kind_fault"] = json!("partial");
        update_state(&lab, &value);
        assert!(lifecycle::destroy(&lab).is_err());
        let before = state(&lab);
        let calls = fs::read(root.path().join("native-calls.jsonl"))?;
        let path = lab.results.join(member);
        if member == "control-case" {
            fs::remove_file(&path)?;
        } else if member == "case-receipts" {
            fs::write(path.join("run-2.json"), "changed receipt")?;
        } else {
            fs::write(&path, "changed metadata")?;
        }
        assert!(lifecycle::destroy(&lab).is_err(), "{member}");
        assert_eq!(state(&lab), before, "{member}: native resources changed");
        assert_eq!(
            fs::read(root.path().join("native-calls.jsonl"))?,
            calls,
            "{member}: native command started"
        );
    }
    Ok(())
}
#[test]
fn metadata_move_cutpoints_resume_but_duplicate_locations_refuse() -> Result<()> {
    for duplicate in [false, true] {
        let root = fixture();
        let (lab, _) = stateful_lab(root.path());
        receipt_case(&lab.results, "run-2", "control")?;
        lifecycle::down(&lab)?;
        let mut value = state(&lab);
        value["kind_fault"] = json!("partial");
        update_state(&lab, &value);
        assert!(lifecycle::destroy(&lab).is_err());
        let intent = load(&lab.results.join("destroy-intent.json"))?;
        let archive = lab
            .results
            .join("retired")
            .join(string(&intent, "archive")?);
        if duplicate {
            fs::copy(
                lab.results.join("control-case"),
                archive.join("control-case"),
            )?;
            let before = state(&lab);
            let calls = fs::read(root.path().join("native-calls.jsonl"))?;
            assert!(lifecycle::destroy(&lab).is_err());
            assert_eq!(state(&lab), before);
            assert_eq!(fs::read(root.path().join("native-calls.jsonl"))?, calls);
        } else {
            for member in ["control-case", "case-receipts", "kubeconfig-identity.json"] {
                fs::rename(lab.results.join(member), archive.join(member))?;
            }
            lifecycle::destroy(&lab)?;
            lifecycle::destroy(&lab)?;
            assert!(state(&lab)["nodes"].as_object().unwrap().is_empty());
            assert!(state(&lab)["volumes"].as_object().unwrap().is_empty());
            assert_eq!(text(&archive.join("control-case"))?, "run-2");
        }
    }
    Ok(())
}

#[test]
fn completed_destroy_is_idempotent() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    lifecycle::destroy(&lab).unwrap();
    let before = read(&lab.results.join("cleanup-12345.json")).unwrap();
    lifecycle::destroy(&lab).unwrap();
    assert_eq!(
        before,
        read(&lab.results.join("cleanup-12345.json")).unwrap()
    );
}
#[test]
fn altered_witness_blocks_pending_destroy_before_native_commands() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    fs::write(lab.results.join("cases/run-2/a.jsonl"), "corrupt").unwrap();
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!root.path().join("calls").exists());
    assert!(lab.results.join("cases").exists());
}
#[test]
fn replaced_archive_owner_refuses_all_native_deletion() {
    let root = fixture();
    let (lab, mut intent) = pending_destroy(root.path());
    intent["cluster"] = json!("foreign");
    write(
        &lab.results.join("retired/12345/archive-owner.json"),
        &intent,
    );
    fs::set_permissions(
        lab.results.join("retired/12345"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn foreign_archive_contents_are_never_adopted() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    directory(&lab.results.join("retired")).unwrap();
    private_directory(&lab.results.join("retired/12345")).unwrap();
    fs::write(lab.results.join("retired/12345/foreign"), "preserve").unwrap();
    assert!(lifecycle::destroy(&lab).is_err());
    assert_eq!(
        read(&lab.results.join("retired/12345/foreign")).unwrap(),
        b"preserve"
    );
    assert!(!root.path().join("calls").exists());
}
#[test]
fn archive_directory_creation_cutpoint_resumes() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    directory(&lab.results.join("retired")).unwrap();
    private_directory(&lab.results.join("retired/12345")).unwrap();
    lifecycle::destroy(&lab).unwrap();
    assert!(lab.results.join("cleanup-12345.json").exists());
}
#[test]
fn partial_owned_owner_publication_can_resume() {
    let root = fixture();
    let (lab, intent) = pending_destroy(root.path());
    let archive = lab.results.join("retired/12345");
    directory(archive.parent().unwrap()).unwrap();
    private_directory(&archive).unwrap();
    let bytes = serde_json::to_vec_pretty(&intent).unwrap();
    fs::write(archive.join(".controller-123-1-0"), &bytes[..20]).unwrap();
    fs::set_permissions(
        archive.join(".controller-123-1-0"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    lifecycle::destroy(&lab).unwrap();
    assert!(lab.results.join("cleanup-12345.json").exists());
    assert!(archive.join(".controller-123-1-0").exists());
}
#[test]
fn unrelated_owner_staging_bytes_block_resume() {
    let root = fixture();
    let (lab, _) = pending_destroy(root.path());
    let archive = lab.results.join("retired/12345");
    directory(archive.parent().unwrap()).unwrap();
    private_directory(&archive).unwrap();
    fs::write(archive.join(".controller-123-1-0"), "not an owner receipt").unwrap();
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn archived_cases_move_cutpoint_resumes() {
    let root = fixture();
    let (lab, intent) = pending_destroy(root.path());
    let archive = lab.results.join("retired/12345");
    write(&archive.join("archive-owner.json"), &intent);
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(lab.results.join("cases"), archive.join("cases")).unwrap();
    lifecycle::destroy(&lab).unwrap();
    assert!(lab.results.join("cleanup-12345.json").exists());
}
#[test]
fn duplicate_active_and_archived_member_is_ambiguous() {
    let root = fixture();
    let (lab, intent) = pending_destroy(root.path());
    let archive = lab.results.join("retired/12345");
    write(&archive.join("archive-owner.json"), &intent);
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
    write(&archive.join("cases/foreign/fixture.json"), &json!({}));
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn receipt_context_mismatch_refuses_cleanup() {
    let root = fixture();
    let (lab, mut intent) = pending_destroy(root.path());
    intent["context"] = json!("unrelated");
    write(&lab.results.join("destroy-intent.json"), &intent);
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!root.path().join("calls").exists());
}
#[test]
fn bootstrap_intent_remains_visible_to_cleanup_after_creation_loss() {
    let root = fixture();
    let lab = fake_lab(root.path(), &[]);
    write(
        &lab.results.join("bootstrap-intent.json"),
        &json!({"cluster":CLUSTER,"state":"ambiguous"}),
    );
    let error = lifecycle::destroy(&lab).unwrap_err();
    assert!(error.to_string().contains("Interrupted infrastructure"));
    assert!(!root.path().join("calls").exists());
}
#[test]
fn stopped_truncated_journal_cannot_reduce_readback_expectations() {
    let root = fixture();
    prerequisites(root.path());
    let path = root.path().join("cases/run-2/a.jsonl");
    let mut bytes = read(&path).unwrap();
    bytes.pop();
    fs::write(&path, bytes).unwrap();
    assert!(require_cases(root.path())
        .unwrap_err()
        .to_string()
        .contains("Truncated"));
    assert!(verify_stopped_case(path.parent().unwrap()).is_err());
}
#[test]
fn complete_journal_counts_must_match_finalization() {
    let root = fixture();
    prerequisites(root.path());
    let path = root.path().join("cases/run-2/case-status.json");
    let mut status = load(&path).unwrap();
    status["a_acknowledged"] = json!(2);
    write(&path, &status);
    assert!(require_cases(root.path()).is_err());
    assert!(verify_stopped_case(path.parent().unwrap()).is_err());
}
#[test]
fn new_trial_publication_requires_postcleanup_completion() {
    let root = fixture();
    prerequisites(root.path());
    receipt_case(root.path(), "run-2", "healthy").unwrap();
    assert!(require_cases(root.path()).is_err());
    assert!(require_completion(root.path(), "run-2").is_err());
    write(
        &root.path().join("cases/run-2/controller-complete.json"),
        &json!({"passed":true}),
    );
    assert_eq!(require_cases(root.path()).unwrap(), vec!["run-2"]);
}
#[test]
fn report_can_be_atomically_updated_without_mutating_original() {
    let root = fixture();
    let old = root.path().join("QUALIFICATION.json");
    let new = root.path().join("RUST_QUALIFICATION.json");
    fs::write(&old, "historical").unwrap();
    publish(&new, &json!({"rows":1})).unwrap();
    publish(&new, &json!({"rows":2})).unwrap();
    assert_eq!(load(&new).unwrap()["rows"], 2);
    assert_eq!(read(&old).unwrap(), b"historical");
}
#[test]
fn default_cargo_target_is_not_a_controller_build_input() {
    let root = fixture();
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        fs::write(root.path().join(name), name).unwrap();
    }
    directory(&root.path().join("src")).unwrap();
    directory(&root.path().join("tests")).unwrap();
    fs::write(root.path().join("src/main.rs"), "fn main(){}\n").unwrap();
    let before = controller_manifest(root.path()).unwrap();
    directory(&root.path().join("target/debug")).unwrap();
    fs::write(
        root.path().join("target/debug/output"),
        "arbitrary compiler output",
    )
    .unwrap();
    assert_eq!(before, controller_manifest(root.path()).unwrap());
    fs::write(root.path().join("src/new.rs"), "#error\n").unwrap();
    assert_ne!(before, controller_manifest(root.path()).unwrap());
}
#[test]
fn capture_disappearance_fences_owned_process_on_error() {
    let root = fixture();
    let native = Native::new(root.path().to_owned()).unwrap();
    let sentinel = root.path().join("escaped");
    let remover_root = root.path().to_owned();
    let remover = thread::spawn(move || {
        for _ in 0..100 {
            let captures = remover_root.join("results/process-evidence");
            if let Ok(files) = fs::read_dir(&captures) {
                for file in files.flatten() {
                    if file.path().extension().is_some_and(|s| s == "stdout") {
                        fs::remove_file(file.path()).unwrap();
                        return;
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    let error = native
        .output(
            &[
                "/bin/sh",
                "-c",
                &format!(
                    "sleep 1; touch {}; sleep 10",
                    shell_quote(sentinel.to_str().unwrap())
                ),
            ],
            "",
            Duration::from_secs(3),
        )
        .err()
        .unwrap();
    remover.join().unwrap();
    assert!(error.to_string().contains("No such file") || error.to_string().contains("os error"));
    thread::sleep(Duration::from_millis(1200));
    assert!(!sentinel.exists());
}

fn stateful_lab(root: &Path) -> (Lab, Value) {
    let mut lab = Lab::new(root.to_owned()).unwrap();
    lab.endpoint = "unix:///offline-fixture.sock".into();
    lab.native.env.insert(
        "SLATE_FIXTURE_ROOT".into(),
        root.to_string_lossy().into_owned(),
    );
    let bin = root.join("native-bin");
    directory(&bin).unwrap();
    for name in ["docker", "kind"] {
        symlink(env!("CARGO_BIN_EXE_native-fixture"), bin.join(name)).unwrap();
    }
    directory(&root.join(".build/bin")).unwrap();
    symlink(
        env!("CARGO_BIN_EXE_native-fixture"),
        root.join(".build/bin/kubectl"),
    )
    .unwrap();
    lab.native
        .env
        .insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
    let mut nodes = json!({});
    let mut ids = json!({});
    let mut volumes = json!({});
    for (index, name) in [
        format!("{CLUSTER}-control-plane"),
        WORKER.into(),
        SECOND.into(),
    ]
    .iter()
    .enumerate()
    {
        let id = format!("native-id-{index}");
        let volume = format!("volume-{index}");
        ids[name] = json!(id);
        nodes[name] = json!({"Id":id,"Mounts":[{"Type":"volume","Name":volume}],"Config":{"Labels":{"io.x-k8s.kind.cluster":CLUSTER}},"State":{"Paused":false}});
        volumes[&volume] = json!({"Name":volume,"Driver":"local","Scope":"local","CreatedAt":"2026-11-29T01:00:00Z","Labels":{},"Options":null});
    }
    let state = json!({"nodes":nodes,"volumes":volumes,"namespace":"namespace-original","kind_fault":null,"namespace_fault":null});
    write(&root.join("native-state.json"), &state);
    write(&lab.results.join("cluster-owner.json"), &ids);
    prerequisites(&lab.results);
    fs::write(lab.results.join("control-case"), "run-2").unwrap();
    fs::write(lab.kubeconfig(), "owned lab config").unwrap();
    write(
        &lab.results.join("kubeconfig-identity.json"),
        &json!({"version":1,"root":lab.root,"endpoint":lab.endpoint,"sha256":file_hash(&lab.kubeconfig()).unwrap()}),
    );
    let proof = source_digest(&lab.results.join("cases")).unwrap();
    let teardown = json!({"version":1,"cluster":CLUSTER,"context":CONTEXT,"root":lab.root,"endpoint":lab.endpoint,"kubeconfig":lab.kubeconfig(),"nodes":ids,"source_proof":proof,"namespace_uid":"namespace-original"});
    write(&lab.results.join("teardown-intent.json"), &teardown);
    (lab, state)
}
fn state(lab: &Lab) -> Value {
    load(&lab.root.join("native-state.json")).unwrap()
}
fn update_state(lab: &Lab, value: &Value) {
    write(&lab.root.join("native-state.json"), value);
}
#[test]
fn managed_pod_create_and_delete_are_bound_to_the_sealed_uid() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("owned-probe", &["source"], WORKER)?;
    let request = load(&lab.results.join("pod-tasks/owned-probe/request.json"))?;
    let native = load(&lab.results.join("pod-tasks/owned-probe/native.json"))?;
    let mut value = state(&lab);
    value["pods"]["owned-probe"]["status"] = json!({"phase":"Succeeded","containerStatuses":[{"name":"workload","state":{"terminated":{"exitCode":0,"reason":"Completed"}}}]});
    update_state(&lab, &value);
    assert_eq!(lab.finish("owned-probe")?, "native workload output");
    lab.remove_pod("owned-probe")?;
    assert!(state(&lab)["pods"].get("owned-probe").is_none());
    assert_eq!(
        state(&lab)["last_pod_delete"]["preconditions"]["uid"],
        native["uid"]
    );
    assert_eq!(request["namespace_uid"], "namespace-original");
    require_finished_pods(&lab.results)?;
    lifecycle::down(&lab)?;
    lifecycle::destroy(&lab)?;
    let report = entries(&lab.results)?
        .into_iter()
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cleanup-")
        })
        .unwrap();
    let archived = lab
        .results
        .join("retired")
        .join(string(&load(&report)?, "archive")?)
        .join("pod-tasks/owned-probe");
    assert_eq!(load(&archived.join("request.json"))?, request);
    assert!(!lab.results.join("pod-tasks").exists());
    fs::write(
        archived.join("request.json"),
        "changed retained task evidence",
    )?;
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("Reserved archive member evidence changed"));
    Ok(())
}
#[test]
fn pod_collision_and_lost_create_response_never_adopt_or_replay() -> Result<()> {
    for collision in [false, true] {
        let root = fixture();
        let (lab, mut value) = stateful_lab(root.path());
        if collision {
            value["pods"]["ambiguous-probe"] =
                json!({"metadata":{"uid":"foreign"},"sentinel":"keep"});
        } else {
            value["pod_create_fault"] = json!("after");
        }
        update_state(&lab, &value);
        assert!(lab
            .pod("ambiguous-probe", &["writer", "run-1", "a"], WORKER)
            .is_err());
        let task = lab.results.join("pod-tasks/ambiguous-probe");
        assert!(task.join("request.json").exists());
        assert!(!task.join("native.json").exists());
        assert!(lifecycle::require_active(&lab.results, "down").is_err());
        let calls = fs::read(root.path().join("native-calls.jsonl"))?;
        assert!(lab
            .pod("ambiguous-probe", &["writer", "run-1", "a"], WORKER)
            .is_err());
        assert_eq!(fs::read(root.path().join("native-calls.jsonl"))?, calls);
        if collision {
            assert_eq!(state(&lab)["pods"]["ambiguous-probe"]["sentinel"], "keep");
        } else {
            assert_eq!(
                state(&lab)["pods"]["ambiguous-probe"]["metadata"]["uid"],
                "pod-original-ambiguous-probe"
            );
        }
    }
    Ok(())
}
#[test]
fn replaced_pod_is_not_accepted_polled_or_deleted() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("replaced-probe", &["source"], WORKER)?;
    let mut value = state(&lab);
    value["pods"]["replaced-probe"]["metadata"]["uid"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lab
        .finish("replaced-probe")
        .unwrap_err()
        .to_string()
        .contains("UID changed"));
    assert!(lab.remove_pod("replaced-probe").is_err());
    assert_eq!(
        state(&lab)["pods"]["replaced-probe"]["metadata"]["uid"],
        "replacement"
    );
    assert!(state(&lab)["last_pod_delete"].is_null());
    Ok(())
}
#[test]
fn replacement_during_name_addressed_logs_is_not_published_as_owned_output() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("logs-probe", &["source"], WORKER)?;
    let mut value = state(&lab);
    value["pods"]["logs-probe"]["status"] = json!({"phase":"Succeeded","containerStatuses":[{"name":"workload","state":{"terminated":{"exitCode":0,"reason":"Completed"}}}]});
    value["pod_logs_fault"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lab
        .finish("logs-probe")
        .unwrap_err()
        .to_string()
        .contains("UID changed"));
    assert!(!lab.results.join("pod-logs-probe.log").exists());
    assert!(!lab.results.join("pod-logs-probe.json").exists());
    assert_eq!(
        state(&lab)["pods"]["logs-probe"]["metadata"]["uid"],
        "foreign-during-logs"
    );
    Ok(())
}
#[test]
fn replacement_observed_after_deletion_wait_keeps_task_unresolved() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("wait-probe", &["source"], WORKER)?;
    let mut value = state(&lab);
    value["pod_wait_fault"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lab
        .remove_pod("wait-probe")
        .unwrap_err()
        .to_string()
        .contains("reappeared"));
    assert_eq!(
        state(&lab)["pods"]["wait-probe"]["metadata"]["uid"],
        "foreign-after-delete"
    );
    assert!(!lab
        .results
        .join("pod-tasks/wait-probe/deleted.json")
        .exists());
    Ok(())
}
#[test]
fn replacement_between_identity_check_and_delete_is_fenced_by_api_precondition() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("raced-probe", &["source"], WORKER)?;
    let mut value = state(&lab);
    value["pod_delete_fault"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lab.remove_pod("raced-probe").is_err());
    assert_eq!(
        state(&lab)["pods"]["raced-probe"]["metadata"]["uid"],
        "foreign-replacement"
    );
    assert_eq!(
        state(&lab)["last_pod_delete"]["preconditions"]["uid"],
        "pod-original-raced-probe"
    );
    assert!(!lab
        .results
        .join("pod-tasks/raced-probe/deleted.json")
        .exists());
    assert!(lab
        .results
        .join("pod-tasks/raced-probe/delete-intent.json")
        .exists());
    Ok(())
}
#[test]
fn pod_spec_and_token_drift_cannot_supply_a_success_receipt() -> Result<()> {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.pod("spec-probe", &["source"], WORKER)?;
    let original = state(&lab)["pods"]["spec-probe"].clone();
    let request = load(&lab.results.join("pod-tasks/spec-probe/request.json"))?;
    let uid = "pod-original-spec-probe";
    validate_pod_identity(&request["pod"], uid, &original)?;
    for (field, value) in [
        ("command", json!(["/bin/sh", "-c", "exit 0"])),
        (
            "envFrom",
            json!([{"configMapRef":{"name":"unexpected-env"}}]),
        ),
        ("workingDir", json!("/tmp")),
    ] {
        let mut changed = original.clone();
        changed["spec"]["containers"][0][field] = value.clone();
        let error = validate_pod_identity(&request["pod"], uid, &changed).unwrap_err();
        assert!(error.to_string().contains(field), "{field}: {error}");
        let mut explicitly_requested = request["pod"].clone();
        explicitly_requested["spec"]["containers"][0][field] = value;
        validate_pod_identity(&explicitly_requested, uid, &changed)?;
    }
    for pointer in [
        "/metadata/labels/controller-token",
        "/spec/containers/0/args/0",
        "/spec/containers/0/image",
        "/spec/nodeName",
        "/spec/volumes/0/hostPath/path",
        "/spec/containers/0/env/0/value",
        "/spec/containers/0/volumeMounts/0/mountPath",
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = json!("changed");
        assert!(
            validate_pod_identity(&request["pod"], uid, &changed).is_err(),
            "{pointer}"
        );
    }
    let mut injected = original.clone();
    injected["spec"]["containers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"extra"}));
    assert!(validate_pod_identity(&request["pod"], uid, &injected).is_err());
    let mut normal_admission = original;
    normal_admission["spec"]["volumes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"kube-api-access-generated","projected":{"sources":[]}}));
    normal_admission["spec"]["containers"][0]["volumeMounts"].as_array_mut().unwrap().push(json!({"name":"kube-api-access-generated","mountPath":"/var/run/secrets/kubernetes.io/serviceaccount","readOnly":true}));
    validate_pod_identity(&request["pod"], uid, &normal_admission)?;
    Ok(())
}
#[test]
fn nested_cargo_write_paths_reject_linked_ancestors_without_foreign_writes() -> Result<()> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/build-guard.sh");
    for suffix in [
        "controller/release",
        "controller/debug/deps",
        "controller/release/.fingerprint",
        "cargo-home/registry/src",
        "cargo-home/git/checkouts",
    ] {
        let root = fixture();
        let foreign = root.path().join("foreign");
        directory(&foreign)?;
        fs::write(foreign.join("sentinel"), "preserve")?;
        let linked = root.path().join(".build").join(suffix);
        directory(linked.parent().unwrap())?;
        symlink(&foreign, &linked)?;
        let output = std::process::Command::new("sh")
            .arg(&script)
            .current_dir(root.path())
            .env("CARGO_HOME", root.path().join(".build/cargo-home"))
            .env("CARGO_TARGET_DIR", root.path().join(".build/controller"))
            .output()?;
        assert!(!output.status.success(), "{suffix}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Cargo ancestry"));
        assert_eq!(fs::read_dir(&foreign)?.count(), 1);
        assert_eq!(fs::read_to_string(foreign.join("sentinel"))?, "preserve");
    }
    Ok(())
}

#[test]
fn namespace_response_loss_retries_without_reading_deleted_backend() {
    let root = fixture();
    let (lab, mut value) = stateful_lab(root.path());
    value["namespace_fault"] = json!("after");
    update_state(&lab, &value);
    assert!(lifecycle::down(&lab)
        .unwrap_err()
        .to_string()
        .contains("Lost namespace"));
    assert!(state(&lab)["namespace"].is_null());
    lifecycle::down(&lab).unwrap();
    assert!(lab.results.join("verified-down").exists());
}
#[test]
fn replaced_namespace_uid_refuses_delete_request() {
    let root = fixture();
    let (lab, mut value) = stateful_lab(root.path());
    value["namespace"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lifecycle::down(&lab)
        .unwrap_err()
        .to_string()
        .contains("Namespace was replaced"));
    let calls = text(&lab.root.join("native-calls.jsonl")).unwrap();
    assert!(!calls.contains("--raw"));
    assert_eq!(state(&lab)["namespace"], "replacement");
}
#[test]
fn partial_kind_deletion_resumes_without_control_plane() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    assert_eq!(state(&lab)["nodes"].as_object().unwrap().len(), 2);
    lifecycle::destroy(&lab).unwrap();
    assert!(state(&lab)["nodes"].as_object().unwrap().is_empty());
    assert!(state(&lab)["volumes"].as_object().unwrap().is_empty());
}
#[test]
fn lost_full_kind_response_removes_only_receipted_orphan_volumes() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("all");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let mut value = state(&lab);
    assert!(value["nodes"].as_object().unwrap().is_empty());
    value["volumes"]["foreign"] = json!({"Name":"foreign"});
    update_state(&lab, &value);
    lifecycle::destroy(&lab).unwrap();
    assert_eq!(
        state(&lab)["volumes"],
        json!({"foreign":{"Name":"foreign"}})
    );
}
#[test]
fn unknown_node_is_never_adopted_on_partial_destroy_retry() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let mut value = state(&lab);
    value["nodes"]["slatedb-application-foreign"] = json!({"Id":"foreign"});
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("Unknown kind node"));
    assert!(state(&lab)["nodes"]
        .get("slatedb-application-foreign")
        .is_some());
}
#[test]
fn replaced_native_node_blocks_partial_destroy_retry() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let mut value = state(&lab);
    value["nodes"][WORKER]["Id"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("reused"));
    assert_eq!(state(&lab)["nodes"][WORKER]["Id"], "replacement");
}
#[test]
fn replaced_orphan_volume_blocks_removal() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("all");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let mut value = state(&lab);
    value["volumes"]["volume-0"]["CreatedAt"] = json!("replacement");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("volume name reused"));
    assert!(state(&lab)["volumes"].get("volume-0").is_some());
}
#[test]
fn changed_private_kubeconfig_refuses_api_calls_even_with_owned_nodes() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lab.owner().unwrap();
    fs::write(lab.kubeconfig(), "different server with same context name").unwrap();
    let before = text(&lab.root.join("native-calls.jsonl")).unwrap();
    assert!(lab
        .kube(&["get", "namespace", "slatedb-lab"], "")
        .unwrap_err()
        .to_string()
        .contains("kubeconfig differs"));
    assert_eq!(before, text(&lab.root.join("native-calls.jsonl")).unwrap());
}
#[test]
fn symlinked_private_kubeconfig_refuses_api_calls() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    fs::rename(lab.kubeconfig(), lab.results.join("foreign-config")).unwrap();
    symlink(lab.results.join("foreign-config"), lab.kubeconfig()).unwrap();
    assert!(lab.kube(&["get", "pods"], "").is_err());
    assert!(!lab.root.join("native-calls.jsonl").exists());
}
#[test]
fn changed_local_daemon_refuses_pending_destroy_before_native_calls() {
    let root = fixture();
    let (mut lab, _) = pending_destroy(root.path());
    let mut intent = load(&lab.results.join("destroy-intent.json")).unwrap();
    intent["root"] = json!(lab.root);
    intent["endpoint"] = json!(lab.endpoint);
    write(&lab.results.join("destroy-intent.json"), &intent);
    lab.endpoint = "unix:///another-local-daemon.sock".into();
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("endpoint differs"));
    assert!(!root.path().join("calls").exists());
}
#[test]
fn owner_receipt_does_not_bypass_incomplete_bootstrap_guard() {
    let root = fixture();
    write(
        &root.path().join("cluster-owner.json"),
        &json!({"known":"id"}),
    );
    write(
        &root.path().join("bootstrap-intent.json"),
        &json!({"pending":true}),
    );
    for action in [
        "up",
        "test",
        "benchmark",
        "smoke",
        "failover",
        "backend-restart",
    ] {
        assert!(lifecycle::require_active(root.path(), action).is_err());
    }
}
#[test]
fn owned_pause_restoration_runs_after_controller_interrupt() {
    use std::sync::atomic::Ordering;
    let root = fixture();
    let (lab, mut value) = stateful_lab(root.path());
    let case = lab.results.join("cases/run-2");
    value["nodes"][SECOND]["State"]["Paused"] = json!(true);
    let identity = value["nodes"][SECOND].clone();
    update_state(&lab, &value);
    write(&case.join("fault-intent.json"), &json!({"node":identity}));
    lab.native.interrupted.store(true, Ordering::Relaxed);
    slatedb_kubernetes_controller::scenarios::restore_fault(&lab, &case, &identity).unwrap();
    assert_eq!(state(&lab)["nodes"][SECOND]["State"]["Paused"], false);
    assert!(case.join("fault-restored.json").exists());
}
#[test]
fn ambiguous_pause_effect_is_reconciled_by_exact_native_identity() {
    let root = fixture();
    let (lab, mut value) = stateful_lab(root.path());
    let case = lab.results.join("cases/run-2");
    value["nodes"][SECOND]["State"]["Paused"] = json!(true);
    let identity = value["nodes"][SECOND].clone();
    update_state(&lab, &value);
    write(
        &case.join("fault-intent.json"),
        &json!({"node":identity,"launch_outcome":"timeout; effects ambiguous"}),
    );
    slatedb_kubernetes_controller::scenarios::restore_fault(&lab, &case, &identity).unwrap();
    let calls = text(&lab.root.join("native-calls.jsonl")).unwrap();
    assert!(calls.contains("native-id-2"));
    assert_eq!(state(&lab)["nodes"][SECOND]["State"]["Paused"], false);
}

#[test]
fn make_build_guards_precede_every_cargo_entrypoint() {
    let root = fixture();
    let foreign = fixture();
    let fake = root.path().join("cargo-fake");
    let marker = root.path().join("cargo-was-run");
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\ntouch {}\nexit 99\n",
            shell_quote(marker.to_str().unwrap())
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(foreign.path(), root.path().join(".build")).unwrap();
    fs::write(foreign.path().join("sentinel"), "preserve").unwrap();
    let makefile = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("Makefile");
    for target in ["controller", "lint", "format-check", "check"] {
        let status = std::process::Command::new("/usr/bin/make")
            .args([
                "-f",
                makefile.to_str().unwrap(),
                &format!("CARGO={}", fake.display()),
                target,
            ])
            .current_dir(root.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success());
        assert!(!marker.exists());
    }
    assert_eq!(read(&foreign.path().join("sentinel")).unwrap(), b"preserve");
}
#[test]
fn native_fencing_proof_is_required_for_reverification_and_publication() {
    let root = fixture();
    prerequisites(root.path());
    corpus(root.path(), "run-3", "fencing");
    let case = root.path().join("cases/run-3");
    fs::remove_file(case.join("fenced-a.json")).unwrap();
    assert!(require_cases(root.path()).is_err());
    assert!(verify_stopped_case(&case).is_err());
}
#[test]
fn invalid_source_types_and_empty_hashes_are_not_historical_identity() {
    for source in [json!(""), json!(17), json!({}), json!(["hash"])] {
        assert!(report::matrix(&[matrix_trial("invalid", source, "active")]).is_err());
    }
}
#[test]
fn pre_input_failure_flag_cannot_excuse_invoked_data() {
    let root = fixture();
    prerequisites(root.path());
    let status = json!({"passed":false,"pre_input_failure":true});
    assert!(validate_pre_input(&root.path().join("cases/run-2"), &status).is_err());
}
#[test]
fn sampled_actor_array_keeps_first_observation_order() {
    let root = fixture();
    let path = root.path().join("resources.jsonl");
    let pod = |uid: &str, name: &str| json!({"podRef":{"uid":uid,"name":name},"containers":[{"cpu":{"usageNanoCores":100},"memory":{"usageBytes":200}}]});
    fs::write(
        &path,
        format!("{}\n", json!({"pods":[pod("z","first"),pod("a","second")]})),
    )
    .unwrap();
    let value = metrics::resources(&path).unwrap();
    assert_eq!(value["actors"][0]["name"], "first");
    assert_eq!(value["actors"][1]["name"], "second");
}
#[test]
fn passed_case_missing_trial_receipt_is_reported_incomplete() {
    let root = fixture();
    write(
        &root.path().join("config/backend-contract.json"),
        &json!({}),
    );
    write(
        &root.path().join("reports/QUALIFICATION.json"),
        &json!({"limitations":[]}),
    );
    corpus(&root.path().join("results"), "run-2", "healthy");
    let report = report::curate(root.path()).unwrap();
    assert_eq!(report["qualification_complete"], false);
    assert!(report["incomplete_cases"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("trial receipt"));
}
#[test]
fn advisory_lock_is_released_when_owner_is_killed() {
    let root = fixture();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_native-fixture"))
        .args(["--hold-lock", root.path().to_str().unwrap()])
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if root.path().join("lock-ready").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(root.path().join("lock-ready").exists());
    assert!(Lock::acquire(root.path()).is_err());
    child.kill().unwrap();
    child.wait().unwrap();
    Lock::acquire(root.path()).unwrap();
}

fn legacy_fields_equal(original: &Value, current: &Value, path: &str) {
    match original {
        Value::Object(fields) => {
            for (key, value) in fields {
                legacy_fields_equal(
                    value,
                    current
                        .get(key)
                        .unwrap_or_else(|| panic!("Missing original field {path}/{key}")),
                    &format!("{path}/{key}"),
                );
            }
        }
        Value::Array(rows) => {
            let new = current
                .as_array()
                .unwrap_or_else(|| panic!("Expected array at {path}"));
            assert_eq!(rows.len(), new.len(), "Array length at {path}");
            for (index, (a, b)) in rows.iter().zip(new).enumerate() {
                legacy_fields_equal(a, b, &format!("{path}/{index}"));
            }
        }
        Value::Number(a) => {
            let b = current
                .as_number()
                .unwrap_or_else(|| panic!("Expected number at {path}"));
            if a.is_f64() {
                let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
                assert!(
                    (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0),
                    "Float discrepancy at {path}: {a} versus {b}"
                );
            } else {
                if b.is_f64() {
                    // Resource extrema may serialize as integral floats. Compare
                    // their full decimal integers without rounding the original.
                    let value = b.as_f64().unwrap();
                    assert_eq!(value.fract(), 0.0, "Non-integral value at {path}");
                    let value = if value == 0.0 { 0.0 } else { value };
                    assert_eq!(
                        a.to_string(),
                        format!("{value:.0}"),
                        "Exact integer/count discrepancy at {path}"
                    );
                } else {
                    assert_eq!(a, b, "Exact integer/count discrepancy at {path}");
                }
            }
        }
        _ => assert_eq!(original, current, "Historical field differs at {path}"),
    }
}
#[test]
#[should_panic(expected = "Exact integer/count discrepancy")]
fn historical_parity_rejects_adjacent_integers_above_float_precision() {
    legacy_fields_equal(&json!(1_u64 << 53), &json!((1_u64 << 53) + 1), "/count");
}
#[test]
fn historical_parity_accepts_exactly_integral_resource_extrema() {
    legacy_fields_equal(&json!(380801024_u64), &json!(380801024.0), "/max");
    legacy_fields_equal(&json!(0), &json!(-0.0), "/min");
    legacy_fields_equal(&json!(u64::MAX), &json!(u64::MAX), "/count");
}
#[test]
#[should_panic(expected = "Exact integer/count discrepancy")]
fn historical_parity_rejects_float_rounding_of_large_integers() {
    legacy_fields_equal(
        &json!((1_u64 << 53) + 1),
        &json!((1_u64 << 53) as f64),
        "/count",
    );
}
#[test]
#[should_panic(expected = "Non-integral value")]
fn historical_parity_rejects_fractional_replacements_for_integer_fields() {
    legacy_fields_equal(&json!(1), &json!(1.25), "/count");
}
fn historical_rows(original: &Value, current: &Value, keys: &[&str]) -> Value {
    let originals = original.as_array().unwrap();
    let current = current.as_array().unwrap();
    let same = |a: &Value, b: &Value| keys.iter().all(|key| a[*key] == b[*key]);
    for old in originals {
        assert!(
            keys.iter().any(|key| !old[*key].is_null()),
            "Missing stable historical identity"
        );
        assert_eq!(
            current.iter().filter(|row| same(old, row)).count(),
            1,
            "Historical identity missing or duplicated: {old}"
        );
    }
    json!(current
        .iter()
        .filter(|row| originals.iter().any(|old| same(old, row)))
        .collect::<Vec<_>>())
}
#[test]
fn historical_cohort_selection_allows_new_evidence_but_not_missing_or_changed_originals() {
    let original = json!([{"run":"old", "acks":17}]);
    let current = json!([{"run":"old", "acks":17}, {"run":"new", "acks":99}]);
    legacy_fields_equal(
        &original,
        &historical_rows(&original, &current, &["run"]),
        "",
    );
    assert!(std::panic::catch_unwind(|| historical_rows(
        &original,
        &json!([{"run":"new"}]),
        &["run"]
    ))
    .is_err());
    assert!(std::panic::catch_unwind(|| historical_rows(
        &original,
        &json!([{"run":"old"},{"run":"old"}]),
        &["run"]
    ))
    .is_err());
    let changed = json!([{"run":"old", "acks":18}, {"run":"new", "acks":99}]);
    assert!(std::panic::catch_unwind(|| legacy_fields_equal(
        &original,
        &historical_rows(&original, &changed, &["run"]),
        ""
    ))
    .is_err());
}

fn historical_replay_available(original: &Value, results: &Path) -> Result<bool> {
    let declared = original["trials"].as_array().unwrap();
    let mut present = 0;
    for trial in declared {
        let path = results.join(format!("trial-{}.json", string(trial, "run")?));
        match fs::symlink_metadata(path) {
            Ok(_) => present += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::ensure!(
        present == 0 || present == declared.len(),
        "Partial historical cohort: {present}/{} declared trials present",
        declared.len()
    );
    Ok(present != 0)
}
#[test]
fn historical_replay_gate_distinguishes_native_only_from_partial_historical_results() {
    let root = fixture();
    let original = json!({"trials":[{"run":"old-a"},{"run":"old-b"}]});
    write(
        &root.path().join("trial-native-smoke.json"),
        &json!({"run":"native-smoke"}),
    );
    assert!(!historical_replay_available(&original, root.path()).unwrap());
    // Presence only selects the cohort; replay must still parse and verify it.
    fs::write(root.path().join("trial-old-a.json"), b"corrupt evidence").unwrap();
    assert!(historical_replay_available(&original, root.path())
        .unwrap_err()
        .to_string()
        .contains("Partial historical cohort"));
    fs::write(root.path().join("trial-old-b.json"), b"corrupt evidence").unwrap();
    assert!(historical_replay_available(&original, root.path()).unwrap());
    assert!(load(&root.path().join("trial-old-a.json")).is_err());
}

#[test]
fn historical_native_report_replay_preserves_every_original_field_when_evidence_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let original = load(&root.join("reports/QUALIFICATION.json")).unwrap();
    if !historical_replay_available(&original, &root.join("results")).unwrap() {
        eprintln!("Original historical cohort unavailable; native-only evidence is not historical replay evidence");
        return;
    }
    let mut actual = report::curate(root).unwrap();
    // Native validation appends evidence to this retained lab. Replay the
    // original cohort without treating later trials as historical measurements.
    for (field, keys) in [
        ("trials", &["run"][..]),
        ("failed_cases", &["run"][..]),
        ("backend_restarts", &["old_uid", "new_uid"][..]),
        (
            "cleanup",
            &["archive", "source_proof", "node_volumes_removed"][..],
        ),
    ] {
        actual[field] = historical_rows(&original[field], &actual[field], keys);
    }
    actual["matrix"] = json!(report::matrix(actual["trials"].as_array().unwrap()).unwrap());
    legacy_fields_equal(&original, &actual, "");
}

#[test]
fn receipted_pre_input_failure_is_excluded_only_after_zero_input_validation() {
    let root = fixture();
    prerequisites(root.path());
    let case = root.path().join("cases/run-3");
    write(&case.join("fixture.json"), &json!({"run":"run-3","rows":1}));
    fs::write(case.join("a.jsonl"), "").unwrap();
    receipt_case(root.path(), "run-3", "healthy").unwrap();
    write(
        &case.join("case-status.json"),
        &json!({"passed":false,"pre_input_failure":true,"acknowledged":0,"invoked_user_mutations":0}),
    );
    let original = read(&case.join("case-status.json")).unwrap();
    assert_eq!(require_cases(root.path()).unwrap(), vec!["run-2"]);
    assert_eq!(original, read(&case.join("case-status.json")).unwrap());
    fs::write(case.join("a.jsonl"), actor_journal("a")).unwrap();
    assert!(require_cases(root.path())
        .unwrap_err()
        .to_string()
        .contains("Invalid pre-input"));
    fs::write(case.join("a.jsonl"), "").unwrap();
    write(&case.join("opened-a.json"), &json!({"opened":true}));
    assert!(require_cases(root.path())
        .unwrap_err()
        .to_string()
        .contains("Invalid pre-input"));
}
#[test]
fn interrupted_kind_delete_uses_disposable_config_and_retry_allows_missing_active_config() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let original = read(&lab.kubeconfig()).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    assert_eq!(read(&lab.kubeconfig()).unwrap(), original);
    let calls = text(&lab.root.join("native-calls.jsonl")).unwrap();
    let deletion = calls
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["tool"] == "kind" && row["args"][0] == "delete")
        .unwrap();
    let args = deletion["args"].as_array().unwrap();
    let index = args.iter().position(|v| v == "--kubeconfig").unwrap();
    let disposable = Path::new(args[index + 1].as_str().unwrap());
    assert_ne!(disposable, lab.kubeconfig());
    assert!(disposable.starts_with(lab.root.join(".build")));
    assert!(disposable
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("kind-cleanup-"));
    fs::remove_file(lab.kubeconfig()).unwrap();
    lifecycle::destroy(&lab).unwrap();
    assert!(state(&lab)["nodes"].as_object().unwrap().is_empty());
    assert!(state(&lab)["volumes"].as_object().unwrap().is_empty());
}
#[test]
fn pending_destroy_rejects_active_config_symlink_before_any_native_command() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let before = text(&lab.root.join("native-calls.jsonl")).unwrap();
    let foreign = root.path().join("foreign-config");
    fs::write(&foreign, "foreign config; preserve").unwrap();
    fs::remove_file(lab.kubeconfig()).unwrap();
    symlink(&foreign, lab.kubeconfig()).unwrap();
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("Refuse linked"));
    assert_eq!(read(&foreign).unwrap(), b"foreign config; preserve");
    assert_eq!(before, text(&lab.root.join("native-calls.jsonl")).unwrap());
    fs::remove_file(lab.kubeconfig()).unwrap();
    fs::remove_file(&foreign).unwrap();
    symlink(&foreign, lab.kubeconfig()).unwrap();
    assert!(lifecycle::destroy(&lab).is_err());
    assert!(!foreign.exists());
    assert_eq!(before, text(&lab.root.join("native-calls.jsonl")).unwrap());
}
#[test]
fn pending_destroy_rejects_changed_regular_config_before_any_native_command() {
    let root = fixture();
    let (lab, _) = stateful_lab(root.path());
    lifecycle::down(&lab).unwrap();
    let mut value = state(&lab);
    value["kind_fault"] = json!("partial");
    update_state(&lab, &value);
    assert!(lifecycle::destroy(&lab).is_err());
    let before = text(&lab.root.join("native-calls.jsonl")).unwrap();
    fs::write(lab.kubeconfig(), "replacement regular config").unwrap();
    assert!(lifecycle::destroy(&lab)
        .unwrap_err()
        .to_string()
        .contains("kubeconfig changed"));
    assert_eq!(before, text(&lab.root.join("native-calls.jsonl")).unwrap());
}

#[test]
fn copy_success_without_visible_or_exact_bytes_never_reaches_ctr() {
    for mode in ["missing", "corrupt_same_size"] {
        let root = fixture();
        let (lab, mut current) = stateful_lab(root.path());
        current["copy_mode"] = json!(mode);
        update_state(&lab, &current);
        assert!(lab.import_image(IMAGE, &[WORKER]).is_err());
        let current = state(&lab);
        assert!(current["imports"].is_null());
        let calls = text(&root.path().join("native-calls.jsonl")).unwrap();
        assert!(!calls
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|row| row["args"][2] == "ctr"));
        assert!(entries(&lab.root.join(".build"))
            .unwrap()
            .iter()
            .any(|p| p.extension().is_some_and(|e| e == "tar")));
        let outcomes = entries(&lab.results.join("image-imports")).unwrap();
        let outcome = outcomes
            .iter()
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with("-outcome.json")
            })
            .unwrap();
        let result = load(outcome).unwrap();
        assert_eq!(result["passed"], false);
        assert_eq!(result["host_archive_retained_on_failure"], true);
    }
}
#[test]
fn import_cleanup_preserves_unexpected_staging_files_and_reports_failure() {
    let root = fixture();
    let (lab, mut current) = stateful_lab(root.path());
    current["copy_mode"] = json!("extra");
    update_state(&lab, &current);
    assert!(lab.import_image(IMAGE, &[WORKER]).is_err());
    let current = state(&lab);
    let imported = &current["imports"][0];
    let local = root
        .path()
        .join("node-files")
        .join(imported["id"].as_str().unwrap())
        .join(imported["path"].as_str().unwrap().trim_start_matches('/'));
    assert_eq!(
        read(&local.parent().unwrap().join("foreign")).unwrap(),
        b"preserve"
    );
    assert!(!local.exists());
    let outcome = entries(&lab.results.join("image-imports"))
        .unwrap()
        .into_iter()
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-outcome.json")
        })
        .unwrap();
    let outcome = load(&outcome).unwrap();
    assert_eq!(outcome["passed"], false);
    assert!(outcome["cleanup_error"].is_string());
}

#[test]
fn diagnostic_smoke_stays_out_of_matrix_without_excluding_ordinary_benchmark_cells() {
    let ordinary = matrix_trial("benchmark", json!("a".repeat(64)), "active");
    let mut smoke = matrix_trial("migration-smoke", json!("a".repeat(64)), "active");
    smoke["diagnostic_only"] = json!(true);
    smoke["writer-a"]["duration_s"] = json!(0.01);
    let trials = vec![ordinary.clone(), smoke];
    assert_eq!(trials.len(), 2);
    assert_eq!(trials[1]["diagnostic_only"], true);
    assert_eq!(
        report::matrix(&trials).unwrap(),
        report::matrix(&[ordinary]).unwrap()
    );
    assert_eq!(
        report::matrix(&trials).unwrap()[0]["runs"],
        json!(["benchmark"])
    );
    assert_eq!(report::matrix(&trials).unwrap()[0]["repeats"], 1);
}
