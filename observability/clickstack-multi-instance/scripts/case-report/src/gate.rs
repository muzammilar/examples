//! Frozen publication qualification and teardown evidence. No process or storage mutation.
use super::{Result, field, invalid, text, uint};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const SIGNALS: [&str; 3] = ["metrics", "logs", "traces"];
const ROLES: [&str; 10] = [
    "clickstack-clickhouse",
    "mongo1",
    "mongo2",
    "mongo3",
    "app1",
    "app2",
    "alert-scheduler",
    "collector1",
    "collector2",
    "gateway",
];
const WITNESSES: [&str; 5] = [
    "fixture.json",
    "case.json",
    "requests.jsonl",
    "fenced.json",
    "status.json",
];
fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
fn unlinked(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if fs::symlink_metadata(p)?.is_symlink() {
            return Err(invalid("Linked case evidence path"));
        }
    }
    Ok(())
}
fn read_file<T>(path: &Path, read: impl FnOnce(&mut File) -> Result<T>) -> Result<T> {
    unlinked(path)?;
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() {
        return Err(invalid("Expected regular case evidence"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if stamp(&file.metadata()?) != stamp(&before) {
        return Err(invalid("Case evidence changed before reading"));
    }
    let result = read(&mut file)?;
    if stamp(&file.metadata()?) != stamp(&before)
        || stamp(&fs::symlink_metadata(path)?) != stamp(&before)
    {
        return Err(invalid("Case evidence changed during reading"));
    }
    Ok(result)
}
fn bytes(path: &Path) -> Result<Vec<u8>> {
    read_file(path, |f| {
        let mut raw = Vec::new();
        f.take(super::FILE_LIMIT + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > super::FILE_LIMIT {
            return Err(invalid("Oversized case evidence"));
        }
        Ok(raw)
    })
}
fn hash(path: &Path) -> Result<String> {
    read_file(path, |f| {
        let mut digest = Sha256::new();
        let mut raw = [0u8; 65536];
        loop {
            let n = f.read(&mut raw)?;
            if n == 0 {
                break;
            }
            digest.update(&raw[..n]);
        }
        Ok(format!("{:x}", digest.finalize()))
    })
}
fn load(path: &Path) -> Result<Value> {
    serde_json::from_slice(&bytes(path)?).map_err(std::io::Error::other)
}
fn present(path: &Path) -> Result<bool> {
    // Missing optional leaves must not conceal a linked parent.
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.is_symlink() => {
                return Err(invalid("Linked optional evidence ancestry"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
fn truth(value: &Value, key: &str) -> Result<bool> {
    field(value, key)?
        .as_bool()
        .ok_or_else(|| invalid(format!("Expected boolean {key}")))
}
fn object(value: &Value) -> Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| invalid("Expected case evidence object"))
}
fn case_path(root: &Path, value: &Value) -> Result<PathBuf> {
    let id = value.as_str().ok_or_else(|| invalid("Expected case ID"))?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    {
        return Err(invalid("Expected case ID"));
    }
    Ok(root.join("results/cases").join(id))
}
fn cases(root: &Path) -> Result<Vec<PathBuf>> {
    let base = root.join("results/cases");
    if !present(&base)? {
        return Ok(vec![]);
    }
    unlinked(&base)?;
    super::directories(&base)
}
fn fixtures(root: &Path) -> Result<Vec<PathBuf>> {
    let mut result = vec![];
    for case in cases(root)? {
        let fixture = case.join("fixture.json");
        if present(&fixture)? {
            unlinked(&fixture)?;
            result.push(fixture);
        }
    }
    Ok(result)
}
fn fence(telemetry: &Path) -> Result<Value> {
    let mut histories = BTreeMap::new();
    for signal in SIGNALS {
        histories.insert(
            signal,
            hash(&telemetry.join(signal).join("requests.jsonl"))?,
        );
    }
    let target = telemetry.join("fenced.json");
    if present(&target)? {
        let old = load(&target)?;
        if !truth(&old, "actors_stopped")? || old["histories"] != json!(histories) {
            return Err(invalid("Frozen histories changed or actors not stopped"));
        }
    }
    Ok(json!({"actors_stopped":true,"histories":histories}))
}
fn publication(case: &Path) -> Result<Value> {
    let fixture = load(&case.join("fixture.json"))?;
    let requests = uint(&fixture, "requests")?;
    let expected = BTreeMap::from([
        (
            "metrics",
            requests
                .checked_mul(uint(&fixture, "metric_points")?)
                .ok_or_else(|| invalid("Planned count overflow"))?,
        ),
        (
            "logs",
            requests
                .checked_mul(uint(&fixture, "logs_per_request")?)
                .ok_or_else(|| invalid("Planned count overflow"))?,
        ),
        ("traces", requests),
    ]);
    let raw = bytes(&case.join("incident-publisher.log"))?;
    let mut rows = vec![];
    let mut signals = BTreeSet::new();
    for line in raw.split(|v| *v == b'\n').filter(|l| l.ends_with(b"}")) {
        let row: Value = serde_json::from_slice(line).map_err(std::io::Error::other)?;
        let Some(signal) = row
            .get("signal")
            .and_then(Value::as_str)
            .filter(|s| expected.contains_key(s))
        else {
            continue;
        };
        if !signals.insert(signal.to_owned())
            || !truth(&row, "completed")?
            || uint(&row, "emitted_items")? != expected[signal]
            || uint(&row, "planned_items")? != expected[signal]
        {
            return Err(invalid(
                "Incomplete publication must not qualify as the full workload",
            ));
        }
        rows.push(row);
    }
    if rows.len() != 3 {
        return Err(invalid(
            "Incomplete publication must not qualify as the full workload",
        ));
    }
    Ok(json!(rows))
}
fn visit(path: &Path, root: &Path, out: &mut BTreeMap<String, String>) -> Result<()> {
    if !present(path)? {
        return Ok(());
    }
    unlinked(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(invalid("Linked case witness"));
        }
        if kind.is_dir() {
            visit(&path, root, out)?;
        } else if WITNESSES
            .iter()
            .any(|n| path.file_name().is_some_and(|s| s == *n))
        {
            out.insert(
                path.strip_prefix(root)
                    .map_err(std::io::Error::other)?
                    .to_str()
                    .ok_or_else(|| invalid("Non-UTF8 witness path"))?
                    .to_owned(),
                hash(&path)?,
            );
        }
    }
    Ok(())
}
fn witnesses(root: &Path) -> Result<Value> {
    let mut values = BTreeMap::new();
    visit(&root.join("results/cases"), root, &mut values)?;
    Ok(json!(values))
}
fn qualified(case: &Path) -> Result<()> {
    text(&load(&case.join("case.json"))?, "kind")?;
    if text(&load(&case.join("fixture.json"))?, "run")?
        != case.file_name().and_then(|n| n.to_str()).unwrap_or("")
    {
        return Err(invalid("Case and fixture IDs differ"));
    }
    if !present(&case.join("telemetry/fenced.json"))? {
        return Err(invalid("Passed case lacks a source fence"));
    }
    fence(&case.join("telemetry"))?;
    publication(case)?;
    Ok(())
}
fn publication_witnesses(root: &Path) -> Result<Value> {
    let mut hashes = BTreeMap::new();
    for case in cases(root)? {
        let path = case.join("incident-publisher.log");
        if present(&path)? {
            hashes.insert(
                path.strip_prefix(root)
                    .map_err(std::io::Error::other)?
                    .to_str()
                    .ok_or_else(|| invalid("Non-UTF8 publication path"))?
                    .to_owned(),
                hash(&path)?,
            );
        }
    }
    Ok(json!(hashes))
}
fn eligible(root: &Path) -> Result<()> {
    for case in cases(root)? {
        let status = case.join("status.json");
        if !present(&case.join("fixture.json"))?
            || !present(&status)?
            || !truth(&load(&status)?, "passed")?
        {
            return Err(invalid(
                "Failed/incomplete case blocks teardown; preserve original data",
            ));
        }
        qualified(&case)?;
    }
    Ok(())
}
fn receipt(root: &Path) -> Result<Value> {
    let path = root.join("results/verified-down.json");
    if !present(&path)? {
        return Err(invalid(
            "Destruction requires verified telemetry reconciliation; preserve data",
        ));
    }
    let proof = load(&path)?;
    if !truth(&proof, "verified_for_destruction")?
        || field(&proof, "witnesses")? != &witnesses(root)?
    {
        return Err(invalid("Stale teardown receipt"));
    }
    if let Some(recorded) = proof.get("publication_sha256")
        && recorded != &publication_witnesses(root)?
    {
        return Err(invalid("Publication changed after verified stop"));
    }
    Ok(proof)
}
fn states(value: &Value) -> Result<&Map<String, Value>> {
    let values = object(value)?;
    if values.keys().map(String::as_str).collect::<BTreeSet<_>>() != BTreeSet::from(ROLES) {
        return Err(invalid("Changed backend role roster"));
    }
    let mut ids = BTreeSet::new();
    for row in values.values() {
        let id = text(row, "Id")?;
        if id.len() != 64
            || !id
                .bytes()
                .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
            || !ids.insert(id)
        {
            return Err(invalid("Missing/duplicate immutable container identity"));
        }
    }
    Ok(values)
}
fn stopped(before: &Value, after: &Value) -> Result<Value> {
    let before = states(before)?;
    let after = states(after)?;
    let mut containers = BTreeMap::new();
    for role in ROLES {
        let id = text(&before[role], "Id")?;
        if id != text(&after[role], "Id")? || truth(field(&after[role], "State")?, "Running")? {
            return Err(invalid("Changed/running native services did not stop"));
        }
        containers.insert(role, id);
    }
    Ok(json!(containers))
}
pub fn evaluate(root: &Path, mode: &str, request: &Value) -> Result<Value> {
    match mode {
        "cases" => Ok(json!(fixtures(root)?)),
        "plan" => {
            let requests = uint(request, "requests")?;
            let kind = text(request, "kind")?;
            let mut prior = None;
            let mut full = false;
            for path in fixtures(root)? {
                let case = path.parent().unwrap();
                let status = case.join("status.json");
                if !present(&status)? {
                    continue;
                }
                if !truth(&load(&status)?, "passed")? {
                    continue;
                }
                let fixture = load(&path)?;
                let metadata = case.join("case.json");
                if !present(&metadata)? {
                    continue;
                }
                let value = load(&metadata)?;
                let baseline_kind = text(&value, "kind")?;
                if prior.is_none()
                    && uint(&fixture, "requests")? == 100
                    && baseline_kind == "control"
                {
                    qualified(case)?;
                    prior = Some(path.clone());
                }
                if baseline_kind == "full"
                    && uint(&fixture, "requests")? >= 10000
                    && uint(&fixture, "requests")?
                        .checked_mul(uint(&fixture, "metric_points")?)
                        .is_some_and(|n| n >= 1_000_000)
                    && uint(&fixture, "requests")?
                        .checked_mul(uint(&fixture, "logs_per_request")?)
                        .is_some_and(|n| n >= 1_000_000)
                {
                    qualified(case)?;
                    full = true;
                }
            }
            if requests > 100 && prior.is_none() {
                return Err(invalid("Run the verified small control first"));
            }
            if kind.starts_with("failover-") && !full {
                return Err(invalid(
                    "A passing million-record healthy baseline is required",
                ));
            }
            Ok(json!(prior))
        }
        "fence" => fence(&case_path(root, field(request, "case")?)?.join("telemetry")),
        "publication" => publication(&case_path(root, field(request, "case")?)?),
        "witnesses" => witnesses(root),
        "stop" => {
            eligible(root)?;
            Ok(Value::Null)
        }
        "stop-result" => {
            let target = root.join("results").join(if truth(request, "preserve")? {
                "preserved-stop.json"
            } else {
                "verified-down.json"
            });
            if present(&target)? {
                unlinked(&target)?;
                if !fs::symlink_metadata(&target)?.is_file() {
                    return Err(invalid("Unexpected stop receipt output type"));
                }
            }
            let publications = publication_witnesses(root)?;
            if !truth(request, "preserve")? {
                eligible(root)?;
            }
            let containers = stopped(field(request, "before")?, field(request, "after")?)?;
            let proof = json!({"verified_for_destruction":!truth(request,"preserve")?,"containers":containers,"witnesses":witnesses(root)?,"publication_sha256":publications});
            if publications != publication_witnesses(root)? {
                return Err(invalid("Publication changed while recording stop"));
            }
            Ok(proof)
        }
        "receipt" => {
            let proof = receipt(root)?;
            Ok(
                json!({"publication_bound":proof.get("publication_sha256").is_some(),"receipt":proof,"authorizes_deletion":false}),
            )
        }
        "destroy" => {
            let proof = receipt(root)?;
            if proof.get("publication_sha256").is_none() {
                return Err(invalid(
                    "Legacy teardown receipt lacks publication binding; rerun verified down",
                ));
            }
            eligible(root)?;
            let current = states(field(request, "current")?)?;
            let containers = object(field(&proof, "containers")?)?;
            if containers.keys().collect::<BTreeSet<_>>() != current.keys().collect() {
                return Err(invalid("Changed container receipt roster"));
            }
            for role in ROLES {
                if current[role]["Id"] != containers[role]
                    || truth(field(&current[role], "State")?, "Running")?
                {
                    return Err(invalid("Changed/running backend prevents destruction"));
                }
            }
            if field(&proof, "publication_sha256")? != &publication_witnesses(root)? {
                return Err(invalid("Publication changed during deletion validation"));
            }
            Ok(Value::Null)
        }
        _ => Err(invalid("Unknown case gate mode")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    fn fixture(root: &Path) -> Result<PathBuf> {
        let case = root.join("results/cases").join("a".repeat(32));
        fs::create_dir_all(&case)?;
        fs::write(
            case.join("fixture.json"),
            json!({"run":"a".repeat(32),"requests":100,"metric_points":100,"logs_per_request":100})
                .to_string(),
        )?;
        fs::write(
            case.join("case.json"),
            json!({"kind":"control"}).to_string(),
        )?;
        fs::write(case.join("status.json"), json!({"passed":true}).to_string())?;
        let rows=[("metrics",10000),("logs",10000),("traces",100)].map(|(signal,count)|json!({"signal":signal,"completed":true,"planned_items":count,"emitted_items":count}).to_string()+"\n").concat();
        fs::write(case.join("incident-publisher.log"), rows)?;
        for signal in SIGNALS {
            let path = case.join("telemetry").join(signal);
            fs::create_dir_all(&path)?;
            fs::write(path.join("requests.jsonl"), b"original\n")?;
        }
        let proof = fence(&case.join("telemetry"))?;
        fs::write(case.join("telemetry/fenced.json"), proof.to_string())?;
        Ok(case)
    }
    fn states() -> Value {
        json!(
            ROLES
                .iter()
                .enumerate()
                .map(|(i, r)| (
                    r.to_string(),
                    json!({"Id":format!("{i:064x}"),"State":{"Running":false}})
                ))
                .collect::<BTreeMap<_, _>>()
        )
    }
    #[test]
    fn complete_publication_cannot_be_short_duplicate_or_false() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let case = fixture(&root)?;
        assert_eq!(publication(&case)?.as_array().unwrap().len(), 3);
        let original = fs::read_to_string(case.join("incident-publisher.log"))?;
        fs::write(
            case.join("incident-publisher.log"),
            original.clone() + &original,
        )?;
        assert!(publication(&case).is_err());
        fs::write(
            case.join("incident-publisher.log"),
            original.replace("true", "\"true\""),
        )?;
        assert!(publication(&case).is_err());
        fs::write(
            case.join("incident-publisher.log"),
            original.replace("10000", "100"),
        )?;
        assert!(publication(&case).is_err());
        Ok(())
    }
    #[test]
    fn false_or_linked_fence_cannot_authorize_teardown() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let case = fixture(&root)?;
        eligible(&root)?;
        let path = case.join("telemetry/fenced.json");
        let mut proof = load(&path)?;
        proof["actors_stopped"] = json!(false);
        fs::write(&path, proof.to_string())?;
        assert!(eligible(&root).is_err());
        fs::remove_file(&path)?;
        symlink(case.join("missing.json"), &path)?;
        assert!(fence(&case.join("telemetry")).is_err());
        Ok(())
    }
    #[test]
    fn failed_incomplete_and_changed_histories_block_the_native_delete_gate() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let case = fixture(&root)?;
        let current = states();
        let proof = evaluate(
            &root,
            "stop-result",
            &json!({"before":current,"after":current,"preserve":false}),
        )?;
        fs::write(root.join("results/verified-down.json"), proof.to_string())?;
        assert!(evaluate(&root, "destroy", &json!({"current":current})).is_ok());
        fs::write(
            case.join("status.json"),
            json!({"passed":false}).to_string(),
        )?;
        assert!(evaluate(&root, "destroy", &json!({"current":current})).is_err());
        assert!(evaluate(&root, "stop", &json!({})).is_err());
        fs::write(case.join("status.json"), json!({"passed":true}).to_string())?;
        fs::write(case.join("telemetry/logs/requests.jsonl"), "changed")?;
        assert!(evaluate(&root, "destroy", &json!({"current":current})).is_err());
        fs::remove_file(case.join("status.json"))?;
        assert!(evaluate(&root, "stop", &json!({})).is_err());
        Ok(())
    }
    #[test]
    fn container_replacement_and_preservation_never_authorize_delete() -> Result<()> {
        let before = states();
        let mut after = before.clone();
        after["app1"]["Id"] = json!("replaced");
        assert!(stopped(&before, &after).is_err());
        after = before.clone();
        after["app1"]["State"]["Running"] = json!(true);
        assert!(stopped(&before, &after).is_err());
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let proof = evaluate(
            &root,
            "stop-result",
            &json!({"before":before,"after":before,"preserve":true}),
        )?;
        fs::create_dir_all(root.join("results"))?;
        fs::write(root.join("results/verified-down.json"), proof.to_string())?;
        assert!(evaluate(&root, "destroy", &json!({"current":before})).is_err());
        Ok(())
    }
    #[test]
    fn failed_cases_do_not_establish_control_or_full_baselines() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let case = fixture(&root)?;
        assert!(evaluate(&root, "plan", &json!({"requests":10000,"kind":"full"})).is_ok());
        assert!(
            evaluate(
                &root,
                "plan",
                &json!({"requests":10000,"kind":"failover-app"})
            )
            .is_err()
        );
        fs::write(
            case.join("status.json"),
            json!({"passed":false}).to_string(),
        )?;
        assert!(evaluate(&root, "plan", &json!({"requests":10000,"kind":"full"})).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod qualification_tests {
    use super::*;
    fn case(root: &Path, id: &str, kind: &str, requests: u64) -> Result<PathBuf> {
        let case = root.join("results/cases").join(id);
        fs::create_dir_all(&case)?;
        fs::write(
            case.join("fixture.json"),
            json!({"run":id,"requests":requests,"metric_points":100,"logs_per_request":100})
                .to_string(),
        )?;
        fs::write(case.join("case.json"), json!({"kind":kind}).to_string())?;
        fs::write(case.join("status.json"), json!({"passed":true}).to_string())?;
        let rows = [
            ("metrics", requests * 100),
            ("logs", requests * 100),
            ("traces", requests),
        ]
        .map(|(signal, count)| {
            json!({"signal":signal,"completed":true,"planned_items":count,"emitted_items":count})
                .to_string()
                + "\n"
        })
        .concat();
        fs::write(case.join("incident-publisher.log"), rows)?;
        for signal in SIGNALS {
            let path = case.join("telemetry").join(signal);
            fs::create_dir_all(&path)?;
            fs::write(path.join("requests.jsonl"), "original\n")?;
        }
        fs::write(
            case.join("telemetry/fenced.json"),
            fence(&case.join("telemetry"))?.to_string(),
        )?;
        Ok(case)
    }
    #[test]
    fn a_small_or_stale_full_label_is_not_a_million_record_baseline() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        case(&root, &"a".repeat(32), "control", 100)?;
        let full = case(&root, &"b".repeat(32), "full", 100)?;
        let request = json!({"kind":"failover-app","requests":10000});
        assert!(evaluate(&root, "plan", &request).is_err());
        fs::remove_dir_all(&full)?;
        let full = case(&root, &"b".repeat(32), "full", 10000)?;
        assert!(evaluate(&root, "plan", &request).is_ok());
        fs::write(full.join("telemetry/logs/requests.jsonl"), "changed")?;
        assert!(evaluate(&root, "plan", &request).is_err());
        Ok(())
    }
    #[test]
    fn new_receipts_bind_even_valid_shaped_publication_changes_and_legacy_is_read_only()
    -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let case = case(&root, &"a".repeat(32), "control", 100)?;
        let current = json!(
            ROLES
                .iter()
                .enumerate()
                .map(|(i, r)| (
                    r.to_string(),
                    json!({"Id":format!("{i:064x}"),"State":{"Running":false}})
                ))
                .collect::<BTreeMap<_, _>>()
        );
        let proof = evaluate(
            &root,
            "stop-result",
            &json!({"before":current,"after":current,"preserve":false}),
        )?;
        let receipt_path = root.join("results/verified-down.json");
        fs::write(&receipt_path, proof.to_string())?;
        let log = case.join("incident-publisher.log");
        let original = fs::read_to_string(&log)?;
        fs::write(&log, format!("diagnostic\n{original}"))?;
        eligible(&root)?;
        assert!(evaluate(&root, "destroy", &json!({"current":current})).is_err());
        fs::write(&log, original)?;
        let mut legacy = proof;
        legacy.as_object_mut().unwrap().remove("publication_sha256");
        fs::write(&receipt_path, legacy.to_string())?;
        let before = fs::read(&receipt_path)?;
        assert_eq!(
            evaluate(&root, "receipt", &json!({}))?["publication_bound"],
            false
        );
        assert!(evaluate(&root, "destroy", &json!({"current":current})).is_err());
        assert_eq!(fs::read(&receipt_path)?, before);
        Ok(())
    }
}
