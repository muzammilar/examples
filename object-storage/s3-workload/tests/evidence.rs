use s3_workload::{
    archive_oracles, expected, proxy_report, rustfs_audit, save, seaweed_placement,
    workload::record,
};
use serde_json::json;
use std::{fs, path::PathBuf};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .join("../.build/unit")
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
// Evidence is intentionally retained under this owner's ignored build directory.
#[test]
fn archives_owned_evidence_only() {
    let Fixture(root) = Fixture::new();
    fs::write(root.join("fault-history.json"), "ACK evidence").unwrap();
    fs::write(root.join("unrelated.json"), "user data").unwrap();
    fs::write(root.join("active.log"), "open log").unwrap();
    let archive = archive_oracles(&root, &[]).unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(archive.join("fault-history.json")).unwrap(),
        "ACK evidence"
    );
    assert_eq!(
        fs::read_to_string(root.join("unrelated.json")).unwrap(),
        "user data"
    );
    assert!(root.join("active.log").exists());
    assert!(archive_oracles(&root, &[]).unwrap().is_none());
}
#[test]
fn attempts_are_optional_acks_required() {
    let Fixture(root) = Fixture::new();
    let ack = record("bench/ack", b"ack", 0);
    let unknown = record("bench/unknown", b"maybe", 0);
    save(&root, "benchmark-manifest", &vec![ack.clone()]).unwrap();
    save(&root, "benchmark-attempts", &vec![ack, unknown]).unwrap();
    let (entries, required) = expected(&root, false).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(required.into_iter().collect::<Vec<_>>(), ["bench/ack"]);
}
#[test]
fn conflicting_attempt_cannot_replace_required_witness() {
    let acknowledged = record("bench/ack", b"ack", 0);
    let conflicting = record(&acknowledged.key, b"bad", acknowledged.version);
    for source in ["benchmark-attempts", "fault-history", "churn"] {
        let Fixture(root) = Fixture::new();
        save(&root, "benchmark-manifest", &[&acknowledged]).unwrap();
        match source {
            "benchmark-attempts" => save(&root, source, &[&conflicting]).unwrap(),
            "fault-history" => save(
                &root,
                source,
                &json!([{"object":conflicting,"acked":false}]),
            )
            .unwrap(),
            _ => fs::write(
                root.join("churn.jsonl"),
                format!("{}\n", json!({"stage":"attempt", "object":conflicting})),
            )
            .unwrap(),
        }
        let error = expected(&root, source == "churn").unwrap_err();
        assert!(
            error.to_string().contains("conflicting evidence for key"),
            "{source}: {error}"
        );
    }
}
#[test]
fn merges_historical_and_current_faults() {
    let Fixture(root) = Fixture::new();
    let a = record("churn/old", b"old", 2);
    let b = record("churn/new", b"new", 3);
    save(&root, "fault-history", &json!([{"object":a,"acked":true}])).unwrap();
    fs::write(
        root.join("churn.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"stage":"attempt", "object":b}),
            json!({"stage":"ack", "key":"churn/new"})
        ),
    )
    .unwrap();
    let (entries, required) = expected(&root, true).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(required.len(), 2);
}
#[test]
fn malformed_journal_and_orphan_ack_fail() {
    let Fixture(root) = Fixture::new();
    fs::write(root.join("churn.jsonl"), "{broken\n").unwrap();
    assert!(expected(&root, true).is_err());
    fs::write(
        root.join("churn.jsonl"),
        "{\"stage\":\"ack\",\"key\":\"unknown\"}\n",
    )
    .unwrap();
    assert!(expected(&root, true).is_err());
}
#[test]
fn metadata_round_trips_additional_witness_fields() {
    let mut value = record("key", b"data", 1);
    value
        .extra
        .insert("multipart_part_size".into(), json!(8388608));
    let Fixture(root) = Fixture::new();
    save(&root, "manifest", &vec![value.clone()]).unwrap();
    assert_eq!(expected(&root, false).unwrap().0["key"], value);
}
#[test]
fn proxy_requires_actual_routed_gateways() {
    let header = "# pxname,svname,status,check_status,lbtot,bin,bout,econ,eresp,\n";
    let row = "rgw,rgw0,UP,L7OK,5,1,2,0,0,\n";
    let expected = vec!["rgw0".to_owned()];
    assert_eq!(
        proxy_report(&format!("{header}{row}"), "rgw", &expected).unwrap()["rgw0"]["lbtot"],
        "5"
    );
    for bad in [
        row.replace(",UP,", ",DOWN,"),
        row.replace(",5,", ",0,"),
        String::new(),
        format!("{row}{row}"),
    ] {
        assert!(proxy_report(&format!("{header}{bad}"), "rgw", &expected).is_err());
    }
}
#[test]
fn native_topology_rejects_empty_and_duplicate_volumes() {
    let mut statuses = vec![json!({}); 9];
    assert!(seaweed_placement(&statuses).is_err());
    for n in [0, 3, 6] {
        statuses[n] = json!({"Volumes":[{"Id":3,"FileCount":7,"Size":42}]});
    }
    assert_eq!(seaweed_placement(&statuses).unwrap()["3"].len(), 3);
    statuses[0]["Volumes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"Id":3,"FileCount":7,"Size":42}));
    assert!(seaweed_placement(&statuses).is_err());
}
#[test]
fn changed_reconstructed_shard_fails() {
    let Fixture(root) = Fixture::new();
    let disks = root.join("disks");
    save(&root, "manifest", &vec![record("data/key", b"data", 0)]).unwrap();
    for n in 0..4 {
        let object = disks.join(n.to_string()).join("lab-objects/data/key");
        fs::create_dir_all(&object).unwrap();
        fs::write(object.join("xl.meta"), "opaque native metadata").unwrap();
        if n == 0 {
            fs::write(object.join("part.1"), "original shard").unwrap();
        }
    }
    rustfs_audit(&root, &disks, true).unwrap();
    rustfs_audit(&root, &disks, false).unwrap();
    fs::write(
        disks.join("0/lab-objects/data/key/part.1"),
        "corrupt shard!",
    )
    .unwrap();
    assert!(
        rustfs_audit(&root, &disks, false)
            .unwrap_err()
            .to_string()
            .contains("fingerprints differ")
    );
    fs::remove_file(disks.join("3/lab-objects/data/key/xl.meta")).unwrap();
    assert!(
        rustfs_audit(&root, &disks, true)
            .unwrap_err()
            .to_string()
            .contains("missing physical")
    );
}
#[test]
fn traversal_in_physical_keys_is_rejected() {
    let Fixture(root) = Fixture::new();
    save(&root, "manifest", &vec![record("../foreign", b"data", 0)]).unwrap();
    assert!(rustfs_audit(&root, &root.join("disks"), true).is_err());
}

#[cfg(unix)]
#[test]
fn archive_symlink_cannot_redirect_witnesses() {
    let Fixture(root) = Fixture::new();
    let foreign = root.join("foreign");
    fs::create_dir(&foreign).unwrap();
    std::os::unix::fs::symlink(&foreign, root.join("previous-runs")).unwrap();
    fs::write(root.join("manifest.json"), "ACK evidence").unwrap();
    assert!(
        archive_oracles(&root, &[])
            .unwrap_err()
            .to_string()
            .contains("symlinked")
    );
    assert!(root.join("manifest.json").exists());
    assert_eq!(fs::read_dir(foreign).unwrap().count(), 0);
}

#[test]
fn truncated_publication_tail_preserves_preceding_acks() {
    let Fixture(root) = Fixture::new();
    let directory = root.join("publication-history");
    fs::create_dir(&directory).unwrap();
    fs::write(
        directory.join("seed-fixture.jsonl"),
        concat!(
            "{\"stage\":\"attempt\",\"id\":\"acked\"}\n",
            "{\"stage\":\"ack\",\"id\":\"acked\"}\n",
            "{\"stage\":\"attempt\",\"id\":\"pending\"}\n",
            "{\"stage\":\"ack\",\"id\":\"pending"
        ),
    )
    .unwrap();
    let inventory = s3_workload::publication::inventory(&root).unwrap();
    assert_eq!(inventory["acknowledged"], 1);
    assert_eq!(inventory["ambiguous"], 1);
    assert_eq!(inventory["truncated_journals"].as_array().unwrap().len(), 1);
    assert!(directory.join("seed-fixture.jsonl").exists());
}

#[test]
fn new_empty_namespace_archives_publication_history_without_erasing_it() {
    let Fixture(root) = Fixture::new();
    fs::create_dir(root.join("publication-history")).unwrap();
    fs::write(
        root.join("publication-history/seed-fixture.jsonl"),
        "retained ACK evidence",
    )
    .unwrap();
    let archived = archive_oracles(&root, &[]).unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(archived.join("publication-history/seed-fixture.jsonl")).unwrap(),
        "retained ACK evidence"
    );
}
