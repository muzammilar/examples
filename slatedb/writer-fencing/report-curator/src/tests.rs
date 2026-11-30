use super::*;
use tempfile::TempDir;

fn saved_case(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join("results").join(name);
    fs::create_dir_all(&path)?;
    fs::write(path.join("fixture.json"), r#"{"rows":10000}"#)?;
    Ok(path)
}

fn report_root() -> Result<TempDir> {
    let root = tempfile::tempdir()?;
    fs::create_dir_all(root.path().join("results/builds"))?;
    fs::create_dir(root.path().join("reports"))?;
    fs::create_dir(root.path().join(".build"))?;
    fs::write(
        root.path().join("results/builds/backend-version.log"),
        "version\nignored\n",
    )?;
    fs::write(
        root.path().join("results/builds/environment-storage.log"),
        "environment\n",
    )?;
    fs::write(root.path().join("results/effective-filer-rules.log"), "{}")?;
    Ok(root)
}

fn manifest(digest: char) -> String {
    format!("{}  src/main.rs\n", digest.to_string().repeat(64))
}

#[test]
fn historical_build_and_per_case_identities_are_independent() -> Result<()> {
    let root = report_root()?;
    let active = saved_case(root.path(), "cases/run-active")?;
    saved_case(root.path(), "retired/1/cases/run-old")?;
    let partial = saved_case(root.path(), "retired/2/cases/run-partial")?;
    fs::write(active.join("image-source.sha256"), manifest('a'))?;
    fs::write(active.join("source-image.json"), r#"{"image_id":"active"}"#)?;
    fs::write(
        partial.join("image-source.sha256"),
        manifest('b').trim_end(),
    )?;
    fs::write(
        root.path().join(".build/image-source.sha256"),
        manifest('c'),
    )?;
    fs::write(
        root.path().join("reports/HISTORICAL_SOURCE.sha256"),
        manifest('d'),
    )?;
    let report = curate(root.path(), OsStr::new("unused-python"))?;
    assert_eq!(
        report["latest_build_check_source"]["manifest"],
        manifest('c')
    );
    assert_eq!(
        report["historical_source_artifact"]["manifest"],
        manifest('d')
    );
    assert_eq!(
        report["cases"][0]["source_provenance"]["manifest"],
        manifest('a')
    );
    assert_eq!(
        report["cases"][0]["source_provenance"]["source_container"]["image_id"],
        "active"
    );
    assert_eq!(report["cases"][1]["source_provenance"]["available"], false);
    assert_eq!(
        report["cases"][1]["source_provenance"]["unavailable"],
        "Missing image-source.sha256"
    );
    assert_eq!(
        report["cases"][2]["source_provenance"]["unavailable"],
        "Incomplete source manifest"
    );
    Ok(())
}

#[test]
fn missing_and_invalid_manifests_remain_distinct() -> Result<()> {
    let root = report_root()?;
    let file = root.path().join(".build/image-source.sha256");
    let report = curate(root.path(), OsStr::new("unused-python"))?;
    assert_eq!(
        report["historical_source_artifact"]["unavailable"],
        "Missing HISTORICAL_SOURCE.sha256"
    );
    assert_eq!(
        report["latest_build_check_source"]["unavailable"],
        "Missing image-source.sha256"
    );
    fs::write(&file, manifest('F'))?;
    let report = curate(root.path(), OsStr::new("unused-python"))?;
    assert_eq!(
        report["latest_build_check_source"]["unavailable"],
        "Invalid source manifest"
    );
    Ok(())
}

#[test]
fn failed_case_and_each_independent_counter_survive() -> Result<()> {
    let root = report_root()?;
    let case = saved_case(root.path(), "retired/1/cases/run-failure")?;
    fs::write(
        case.join("case-status.json"),
        r#"{"passed":false,"error":"failed before write"}"#,
    )?;
    fs::write(
        case.join("storage-contract.json"),
        r#"{"cases":20,"trials":[{"keep_raw":true}]}"#,
    )?;
    for (name, counter) in [("verify", 1), ("verify-100", 2), ("verify-200", 3)] {
        let value = json!({"cpu.stat": format!("usage_usec {counter}\n")});
        fs::write(case.join(format!("cgroup-{name}.json")), value.to_string())?;
    }
    let report = curate(root.path(), OsStr::new("unused-python"))?;
    let row = &report["cases"][0];
    assert_eq!(row["case-status"]["passed"], false);
    assert_eq!(row["storage_contract"], json!({"cases": 20}));
    assert_eq!(
        row["final_cgroup_counters"],
        json!({
            "cgroup-verify": {"cpu.stat": "usage_usec 1\n"},
            "cgroup-verify-100": {"cpu.stat": "usage_usec 2\n"},
            "cgroup-verify-200": {"cpu.stat": "usage_usec 3\n"},
        }),
    );
    Ok(())
}

#[test]
fn sampler_uses_exact_nanoseconds_and_first_visible_successor() -> Result<()> {
    let root = report_root()?;
    let case = saved_case(root.path(), "cases/run-active")?;
    fs::write(
        case.join("disk-samples.tsv"),
        "1 4 /data\n2 8 /data\n3 6 /data\n",
    )?;
    fs::write(
        case.join("opened-b.json"),
        r#"{"opened_at_ns":1795917990012840010}"#,
    )?;
    fs::write(
        case.join("live-reader.jsonl"),
        concat!(
            r#"{"visible":false,"key":"data/b/000001"}"#,
            "\n",
            r#"{"visible":true,"key":"data/a/000001","at_ns":1795917990012840020}"#,
            "\n",
            r#"{"visible":true,"key":"data/b/000001","at_ns":1795917990012840021}"#,
            "\n",
            r#"{"visible":true,"key":"data/b/000002","at_ns":1795917990012840022}"#,
            "\n",
        ),
    )?;
    let row = case_report(&case)?.unwrap();
    assert_eq!(
        row["whole_backend_allocated_bytes"],
        json!({"min":4096,"max":8192,"last":6144})
    );
    assert_eq!(
        row["live_reader"],
        json!({
            "samples": 4,
            "visible": 3,
            "temporarily_missing": 1,
            "first_successor_visibility_after_open_ms": 0.000011,
        }),
    );
    Ok(())
}

#[test]
fn malformed_readers_disk_counters_and_cases_fail_without_a_report() -> Result<()> {
    let root = report_root()?;
    let case = saved_case(root.path(), "cases/run-active")?;
    for (name, raw, error) in [
        ("disk-samples.tsv", "1", "invalid disk sample"),
        (
            "disk-samples.tsv",
            "1 18446744073709551615",
            "invalid disk sample",
        ),
        ("cgroup-verify.json", "{", "EOF"),
        ("storage-contract.json", "[]", "must be an object"),
        (
            "live-reader.jsonl",
            r#"{"visible":3}"#,
            "boolean visibility",
        ),
        (
            "live-reader.jsonl",
            r#"{"visible":true,"key":"data/b/1","at_ns":20}"#,
            "missing evidence",
        ),
    ] {
        let path = case.join(name);
        fs::write(&path, raw)?;
        assert!(case_report(&case).unwrap_err().to_string().contains(error));
        assert_eq!(fs::read_to_string(&path)?, raw);
        fs::remove_file(path)?;
    }
    Ok(())
}

#[test]
fn symlinked_new_case_input_cannot_supply_attribution() -> Result<()> {
    let root = report_root()?;
    let case = saved_case(root.path(), "cases/run-active")?;
    let outside = tempfile::NamedTempFile::new()?;
    std::os::unix::fs::symlink(outside.path(), case.join("source-image.json"))?;
    assert!(
        case_report(&case)
            .unwrap_err()
            .to_string()
            .contains("regular evidence")
    );
    Ok(())
}

#[test]
fn linked_evidence_parent_cannot_supply_attribution() -> Result<()> {
    for name in ["results/builds", "reports", ".build"] {
        let root = report_root()?;
        let actual = root.path().join(name);
        let moved = root.path().join("moved");
        fs::rename(&actual, &moved)?;
        std::os::unix::fs::symlink(&moved, &actual)?;
        let error = curate(root.path(), OsStr::new("python3")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("expected a real evidence directory")
        );
    }
    Ok(())
}

#[test]
fn shared_resource_analyzer_is_projected_and_its_failures_propagate() -> Result<()> {
    let root = report_root()?;
    let scripts = root.path().join("scripts");
    fs::create_dir(&scripts)?;
    let analyzer = scripts.join("resource_report.py");
    fs::write(root.path().join("results/resources-1.jsonl"), "{}\n")?;
    fs::write(
        &analyzer,
        concat!(
            "printf '%s\\n' ",
            "'{\"environment\":{},\"sampled_aggregate_memory_peak_bytes\":4096,",
            "\"actors\":[{\"samples\":2,\"container_lifetime_counters_at_last_sample\":{}}],",
            "\"limits\":[],\"phase_prefix\":null}'\n",
        ),
    )?;
    let report = curate(root.path(), OsStr::new("/bin/sh"))?;
    assert_eq!(
        report["resource_observations"],
        json!([{
            "raw": "resources-1.jsonl",
            "environment": {},
            "sampled_aggregate_memory_peak_bytes": 4096,
            "actors": [{"samples": 2}],
            "limits": [],
        }]),
    );
    fs::write(&analyzer, "printf '%s\\n' 'missing sample' >&2\nexit 7\n")?;
    let error = curate(root.path(), OsStr::new("/bin/sh")).unwrap_err();
    assert!(error.to_string().contains("missing sample"));
    Ok(())
}
