use rustfs_physical_audit::{dispatch, fingerprints, formats, missing_metadata};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "rustfs-audit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let fixture = Self(path);
        let ids = ["slot-0", "slot-1", "slot-2", "slot-3"];
        for i in 0..4 {
            let path = fixture
                .0
                .join(i.to_string())
                .join("disk0/.rustfs.sys/format.json");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, json!({"version":"1","format":"xl","id":"deployment","xl":{"version":"3","distributionAlgo":"SIPMOD+PARITY","sets":[ids],"this":ids[i]}}).to_string()).unwrap();
        }
        fixture
    }
    fn object(&self, key: &str, parts: bool) {
        for i in 0..4 {
            let directory = self
                .0
                .join(i.to_string())
                .join("disk0/lab-objects")
                .join(key);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("xl.meta"), b"opaque native metadata").unwrap();
            if parts {
                fs::create_dir(directory.join("native-version")).unwrap();
                fs::write(
                    directory.join("native-version/part.1"),
                    format!("opaque native shard slot{i}"),
                )
                .unwrap();
            }
        }
    }
    fn request(&self) -> Value {
        json!({"keys":["data/large/one","cases/overwrite","data/inline"],"membership":formats(&self.0).unwrap()})
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[test]
fn snapshot_and_evaluate_preserve_all_slots_and_mutable_case_exclusion() {
    let f = Fixture::new();
    f.object("data/large/one", true);
    f.object("cases/overwrite", true);
    f.object("data/inline", false);
    let mut request = f.request();
    let snapshot = dispatch("snapshot", &f.0, &request).unwrap();
    assert_eq!(
        snapshot["physical-baseline"]["parts"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
    request["baseline"] = snapshot["physical-baseline"].clone();
    let report = dispatch("evaluate", &f.0, &request).unwrap();
    assert_eq!(report["retained_immutable_payload_files"], 4);
    assert_eq!(report["missing_metadata"], json!([]));
    assert_eq!(report["changed_payload_keys"], json!([]));
    fs::write(
        f.0.join("2/disk0/lab-objects/data/large/one/native-version/part.1"),
        b"corrupt",
    )
    .unwrap();
    let report = dispatch("evaluate", &f.0, &request).unwrap();
    assert_eq!(report["changed_payload_keys"], json!(["data/large/one"]));
    fs::remove_file(f.0.join("1/disk0/lab-objects/data/inline/xl.meta")).unwrap();
    assert_eq!(
        missing_metadata(
            &f.0,
            &request["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        )
        .unwrap(),
        vec![("data/inline".to_owned(), 1)]
    );
}
#[test]
fn wrong_slot_repeated_slot_and_deployment_refuse() {
    let f = Fixture::new();
    let path = f.0.join("3/disk0/.rustfs.sys/format.json");
    let original = fs::read_to_string(&path).unwrap();
    for field in ["slot", "deployment", "algorithm"] {
        let mut value: Value = serde_json::from_str(&original).unwrap();
        match field {
            "slot" => value["xl"]["this"] = json!("slot-0"),
            "deployment" => value["id"] = json!("another"),
            _ => value["xl"]["distributionAlgo"] = json!("other"),
        };
        fs::write(&path, value.to_string()).unwrap();
        assert!(formats(&f.0).is_err());
    }
    fs::write(path, original).unwrap();
    f.object("data/x", true);
    let mut request = json!({"keys":["data/x"],"membership":formats(&f.0).unwrap()});
    request["membership"]["deployment"] = json!("foreign");
    assert!(dispatch("snapshot", &f.0, &request).is_err());
}
#[test]
fn exact_part_name_filter_and_all_missing_metadata_are_reported() {
    let f = Fixture::new();
    f.object("data/x", false);
    let directory = f.0.join("0/disk0/lab-objects/data/x");
    for name in ["part.x", "part.1.extra", "not-a-part"] {
        fs::write(directory.join(name), b"ignored").unwrap();
    }
    assert!(
        fingerprints(&f.0, &BTreeSet::from(["data/x".into()]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        missing_metadata(&f.0, &BTreeSet::from(["missing".into()]))
            .unwrap()
            .len(),
        4
    );
}
#[test]
fn bad_keys_empty_required_and_foreign_baseline_fail() {
    let f = Fixture::new();
    for key in ["../secret", "/absolute", "a/../secret", "", "data//x"] {
        assert!(dispatch("files", &f.0, &json!({"key":key,"node":0})).is_err());
    }
    assert!(
        dispatch(
            "snapshot",
            &f.0,
            &json!({"keys":[],"membership":formats(&f.0).unwrap()})
        )
        .is_err()
    );
    f.object("data/x", true);
    assert!(dispatch("evaluate",&f.0,&json!({"keys":["data/x"],"membership":formats(&f.0).unwrap(),"baseline":{"deployment":"other","parts":{}}})).is_err());
}
#[cfg(unix)]
#[test]
fn symlink_parts_metadata_and_disk_ancestors_are_refused() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    f.object("data/x", true);
    let keys = BTreeSet::from(["data/x".into()]);
    let part = f.0.join("0/disk0/lab-objects/data/x/native-version/part.1");
    let copy = f.0.join("copy");
    fs::write(&copy, b"outside object").unwrap();
    fs::remove_file(&part).unwrap();
    symlink(&copy, &part).unwrap();
    assert!(fingerprints(&f.0, &keys).is_err());
    fs::remove_file(part).unwrap();
    let meta = f.0.join("0/disk0/lab-objects/data/x/xl.meta");
    fs::remove_file(&meta).unwrap();
    symlink(&copy, &meta).unwrap();
    assert!(missing_metadata(&f.0, &keys).is_err());
}

#[test]
fn mandatory_large_cohort_cannot_be_removed_from_snapshot_or_golden() {
    let f = Fixture::new();
    f.object("data/large/one", true);
    let mut request = json!({"keys":["data/large/one"],"membership":formats(&f.0).unwrap()});
    let snapshot = dispatch("snapshot", &f.0, &request).unwrap();
    request["baseline"] = snapshot["physical-baseline"].clone();
    let original = request["baseline"].clone();
    request["baseline"]["parts"] = json!({});
    assert!(dispatch("evaluate", &f.0, &request).is_err());
    request["baseline"] = original;
    request["baseline"]["parts"]["data/large/one"]["2"] = json!({});
    assert!(dispatch("evaluate", &f.0, &request).is_err());
    std::fs::remove_file(f.0.join("2/disk0/lab-objects/data/large/one/native-version/part.1"))
        .unwrap();
    assert!(dispatch("snapshot", &f.0, &request).is_err());
}

#[test]
fn stdio_accepts_large_supported_requests() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let f = Fixture::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustfs-physical-audit"))
        .arg("formats")
        .arg(&f.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"extra-fixture-data": "x".repeat(33 * 1024 * 1024)}).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        formats(&f.0).unwrap()
    );
}
