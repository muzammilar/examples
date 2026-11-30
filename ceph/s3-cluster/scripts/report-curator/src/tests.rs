use super::*;
use std::time::Duration;

const FSID: &str = "00000000-0000-0000-0000-000000000009";
const BEFORE: &str = "2026-11-17T06:45:07.946163+0000";
const AFTER: &str = "2026-11-17T06:46:55.309716+0000";

fn saved(root: &Path, name: &str, value: Value) -> io::Result<()> {
    fs::write(root.join(name), value.to_string())
}

fn change(root: &Path, name: &str, mutate: impl FnOnce(&mut Value)) -> io::Result<()> {
    let mut value = read(&root.join(name))?;
    mutate(&mut value);
    saved(root, name, value)
}

fn stamp(root: &Path, name: &str, ns: u64) -> io::Result<()> {
    let time = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 0);
    open(&root.join(name))?.set_modified(time + Duration::from_nanos(ns))
}

fn fixture() -> io::Result<tempfile::TempDir> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut osds = serde_json::Map::new();
    let mut guests = serde_json::Map::new();
    let mut metadata = Vec::new();
    for node in 0..3 {
        let host = format!("ceph{node}");
        let unit = json!({"ActiveState":"active","SubState":"running","MainPID":12,"ExecMainStartTimestampMonotonic":15});
        let mut units = serde_json::Map::from_iter([
            (format!("ceph-mon@{host}.service"), unit.clone()),
            (format!("ceph-radosgw@rgw.{host}.service"), unit.clone()),
        ]);
        if node < 2 {
            units.insert(format!("ceph-mgr@{host}.service"), unit.clone());
        }
        for id in node * 3..(node + 1) * 3 {
            let uuid = format!("00000000-0000-0000-0000-{id:012x}");
            osds.insert(id.to_string(), json!({"uuid":uuid,"host":host}));
            metadata.push(json!({"id":id,"hostname":host}));
            units.insert(format!("ceph-osd@{id}.service"), unit.clone());
        }
        guests.insert(node.to_string(), json!({"boot_id":FSID,"units":units}));
    }
    let native = json!({"fsid":FSID,"osds":osds,"guests":guests,"versions":{"osd":["ceph version 20.2.5 test (tentacle)"]}});
    for (name, value) in [
        (
            "fixture.json",
            json!({"id":"test-fixture","native_identity":{"fsid":FSID,"osds":osds}}),
        ),
        (
            "fault-history.json",
            json!([{"acked":true,"object":{"key":"new"}},{"acked":false}]),
        ),
        ("manifest.json", json!([{"key":"seed"}])),
        ("benchmark-attempts.json", json!([])),
        ("benchmark-manifest.json", json!([])),
        (
            "reconciliation.json",
            json!({"objects_verified":3,"missing_acknowledged_keys":0,"corrupt_objects":0,"stale_versions":0,"extra_or_duplicate_keys":0}),
        ),
        ("native-state.json", native),
        (
            "native-audit.json",
            json!({"osd_metadata":metadata,"deep_scrub":true,"pgs":1,
            "pg_reports":[{"pgid":"1.a","state":"active+clean","acting":[0,3,6],"last_deep_scrub_stamp":AFTER,"stat_sum":{"num_scrub_errors":0}}],
            "deep_scrub_before":{"1.a":BEFORE},
            "pools":[{"size":3,"min_size":2,"pg_num":1,"pg_num_target":1,"pgp_num":1,"pgp_num_target":1}],
            "quorum":{"quorum_names":["ceph0","ceph1","ceph2"]},"status":{"fsid":FSID,"pgmap":{"num_pgs":1}}}),
        ),
    ] {
        saved(root, name, value)?;
    }
    for (name, ns) in [
        ("fault-history.json", 100),
        ("manifest.json", 100),
        ("benchmark-attempts.json", 100),
        ("benchmark-manifest.json", 100),
        ("native-audit.json", 200),
        ("reconciliation.json", 300),
        ("native-state.json", 400),
    ] {
        stamp(root, name, ns)?;
    }
    Ok(temp)
}

fn refuses(root: &Path, label: &str) {
    let error = summarize(root).unwrap_err().to_string();
    assert!(error.contains(label), "{error}");
}

#[test]
fn report_keeps_failed_cases_and_drops_repeated_audit_from_passed_cases() -> io::Result<()> {
    let temp = fixture()?;
    let root = temp.path();
    for name in ["fault-z", "fault-a"] {
        fs::create_dir(root.join(name))?;
    }
    saved(
        root,
        "fault-a/status.json",
        json!({"passed":false,"reason":"rejected"}),
    )?;
    saved(
        root,
        "fault-z/status.json",
        json!({"passed":true,"cleanup_errors":[]}),
    )?;
    saved(
        root,
        "fault-z/result.json",
        json!({"native_audit":{},"duration":0.13787408300413517,"integer":9007199254740993_u64}),
    )?;
    let report = summarize(root)?;
    assert_eq!(report["fixture"], "test-fixture");
    assert_eq!(report["attempts"], 2);
    assert_eq!(report["ack_objects"], 1);
    assert_eq!(report["optional_attempts_present"], 1);
    assert_eq!(
        report["cases"][0],
        json!({"case":"fault-a","passed":false,"reason":"rejected"})
    );
    assert_eq!(
        report["cases"][1]["result"],
        json!({"duration":0.13787408300413517,"integer":9007199254740993_u64})
    );
    saved(
        root,
        "fault-a/status.json",
        json!({"passed":false,"reason":"case not completed"}),
    )?;
    refuses(root, "Unfinished case");
    Ok(())
}

#[test]
fn freshness_checks_the_latest_witness_and_native_state_order_in_nanoseconds() -> io::Result<()> {
    let temp = fixture()?;
    let root = temp.path();
    freshness(root)?;
    for name in ["benchmark-attempts.json", "benchmark-manifest.json"] {
        stamp(root, name, 201)?;
        refuses(root, "Proof predates witness: native-audit");
        stamp(root, name, 100)?;
    }
    stamp(root, "native-state.json", 299)?;
    refuses(root, "Native state predates body readback");
    Ok(())
}

#[test]
fn body_and_shared_native_identity_must_match() -> io::Result<()> {
    let temp = fixture()?;
    let root = temp.path();
    change(root, "reconciliation.json", |value| {
        value["objects_verified"] = json!(1)
    })?;
    refuses(root, "Body/ACK reconciliation failed");
    let temp = fixture()?;
    let root = temp.path();
    change(root, "fixture.json", |value| {
        value["native_identity"]["fsid"] = json!("other")
    })?;
    refuses(root, "Native proof belongs to another fixture");
    change(root, "native-state.json", |value| {
        value["versions"]["osd"][0] = json!("other")
    })?;
    refuses(root, "native daemon version differs");
    Ok(())
}

#[test]
fn audit_checks_distinct_hosts_fresh_scrub_pool_durability_and_quorum() -> io::Result<()> {
    let temp = fixture()?;
    let original = read(&temp.path().join("native-audit.json"))?;
    let state = read(&temp.path().join("native-state.json"))?;
    let osds = field(&state, "osds")?;
    audit::validate(&original, osds)?;
    let controls = [
        (
            "/pg_reports/0/acting",
            json!([0, 1, 6]),
            "placement/checksum",
        ),
        (
            "/pg_reports/0/last_deep_scrub_stamp",
            json!(BEFORE),
            "placement/checksum",
        ),
        (
            "/pg_reports/0/last_deep_scrub_stamp",
            json!("2026-11-17T06:00:00+0000"),
            "placement/checksum",
        ),
        (
            "/pg_reports/0/last_deep_scrub_stamp",
            json!(null),
            "Invalid deep-scrub timestamp",
        ),
        ("/pg_reports/0/stat_sum", json!({}), "num_scrub_errors"),
        (
            "/pg_reports/0/stat_sum/num_scrub_errors",
            json!(1),
            "placement/checksum",
        ),
        ("/deep_scrub_before", json!({"2.a":BEFORE}), "PG coverage"),
        ("/pools/0/min_size", json!(1), "Pool durability"),
        (
            "/quorum/quorum_names",
            json!(["ceph0", "ceph1"]),
            "MON quorum",
        ),
    ];
    for (path, next, message) in controls {
        let mut value = original.clone();
        *value.pointer_mut(path).unwrap() = next;
        let error = audit::validate(&value, osds).unwrap_err().to_string();
        assert!(error.contains(message), "{path}: {error}");
    }
    Ok(())
}

#[test]
fn native_hosts_and_all_pg_counts_bind_to_the_same_fixture() -> io::Result<()> {
    let temp = fixture()?;
    let mut original = read(&temp.path().join("native-audit.json"))?;
    let state = read(&temp.path().join("native-state.json"))?;
    let osds = field(&state, "osds")?;

    let mut foreign = original.clone();
    foreign["osd_metadata"][0]["hostname"] = json!("ceph1");
    foreign["osd_metadata"][3]["hostname"] = json!("ceph0");
    assert!(
        audit::validate(&foreign, osds)
            .unwrap_err()
            .to_string()
            .contains("OSD host inventory")
    );

    let mut second = original["pg_reports"][0].clone();
    second["pgid"] = json!("1.b");
    original["pg_reports"].as_array_mut().unwrap().push(second);
    original["deep_scrub_before"]["1.b"] = json!(BEFORE);
    original["pgs"] = json!(2);
    original["status"]["pgmap"]["num_pgs"] = json!(2);
    original["pools"][0]["pg_num"] = json!(2);
    original["pools"][0]["pg_num_target"] = json!(2);
    audit::validate(&original, osds)?;

    original["pg_reports"].as_array_mut().unwrap().pop();
    original["deep_scrub_before"]
        .as_object_mut()
        .unwrap()
        .remove("1.b");
    original["pgs"] = json!(1);
    assert!(
        audit::validate(&original, osds)
            .unwrap_err()
            .to_string()
            .contains("deep-scrub coverage")
    );
    original["status"]["pgmap"]["num_pgs"] = json!(1);
    assert!(
        audit::validate(&original, osds)
            .unwrap_err()
            .to_string()
            .contains("Pool totals")
    );
    Ok(())
}
