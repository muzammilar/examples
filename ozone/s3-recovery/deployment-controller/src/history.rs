//! A case is expected because it was receipted, never because its journal happens to exist.
use crate::{
    Result,
    deployment::Lab,
    source::{controller_source, inputs},
    state,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
pub fn rows(path: &Path, live: bool) -> Result<Vec<Value>> {
    state::regular(path)?;
    let text = fs::read_to_string(path)?;
    if !live && !text.is_empty() && !text.ends_with('\n') {
        return Err(format!(
            "Stopped witness has an incomplete final record: {}",
            path.display()
        )
        .into());
    }
    let mut rows = Vec::new();
    for line in text.split_inclusive('\n') {
        if !line.ends_with('\n') {
            break;
        }
        rows.push(serde_json::from_str(line)?);
    }
    Ok(rows)
}
pub fn register(lab: &Lab, run: &str, kind: &str) -> Result<()> {
    valid_run(run)?;
    let path = lab.results.join("native-case-inventory.json");
    let mut index: Value = if path.exists() {
        state::read_json(&path)?
    } else {
        json!({"generation":lab.owner(false)?["generation"],"cases":{}})
    };
    if index["cases"].get(run).is_some() {
        return Err("Case identity already registered; never reload existing input".into());
    }
    index["cases"][run] = json!({"kind":kind,"controller_source":controller_source(&lab.root)?,"deployment_inputs":inputs(&lab.root)?,"image":lab.owner(false)?["workload_image"]});
    state::replace_file(&path, &serde_json::to_vec_pretty(&index)?)?;
    Ok(())
}
pub fn valid_run(run: &str) -> Result<()> {
    if run
        .strip_prefix("run-")
        .is_none_or(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("Invalid native run ID".into());
    }
    Ok(())
}
pub fn cases(results: &Path) -> Result<BTreeMap<String, Value>> {
    let path = results.join("native-case-inventory.json");
    state::regular(&path)?;
    let index: Value = state::read_json(&path)?;
    let owner_path = results.join("native-ownership.json");
    if owner_path.exists() {
        let owner: Value = state::read_json(&owner_path)?;
        if index["generation"] != owner["generation"] {
            return Err("Expected-case inventory belongs to another native generation".into());
        }
    }
    let map = index["cases"]
        .as_object()
        .ok_or("Missing expected-case index")?;
    if map.is_empty() {
        return Err("No expected cases".into());
    }
    let actual = results.join("native-state/cases");
    state::real_tree(&actual, false)?;
    let names = fs::read_dir(&actual)?
        .map(|e| e.map(|x| x.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    if names != map.keys().cloned().collect() {
        return Err("Actual case directories differ from durable expected-case index".into());
    }
    let mut out = BTreeMap::new();
    for (run, entry) in map {
        valid_run(run)?;
        let dir = actual.join(run);
        state::real_tree(&dir, false)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err("Case root must be a real directory".into());
        }
        let fixture: Value = state::read_json(&dir.join("fixture.json"))?;
        if fixture["run"] != *run {
            return Err("Fixture/case identity mismatch".into());
        }
        state::regular(&dir.join("writer.jsonl"))?;
        let status: Value = state::read_json(&dir.join("case-status.json"))?;
        if status["passed"] == true && entry["kind"] == "healthy" {
            state::regular(&dir.join("multipart.jsonl"))?;
        }
        if status["passed"] == true {
            completed_summary(&dir)?;
            let seal: Value = state::read_json(&dir.join("source-seal.json"))?;
            if seal != sealed_files(&dir)? {
                return Err("Completed case witnesses changed after source seal".into());
            }
        }
        out.insert(run.clone(), entry.clone());
    }
    Ok(out)
}
pub fn inventory(dir: &Path) -> Result<(BTreeMap<String, Value>, BTreeMap<String, Value>)> {
    let mut attempts = BTreeMap::new();
    let mut ack = BTreeMap::new();
    let mut terminal = BTreeSet::new();
    for file in ["writer.jsonl", "multipart.jsonl"] {
        let path = dir.join(file);
        if !path.exists() {
            if file == "writer.jsonl" {
                return Err("Missing required writer witness".into());
            }
            continue;
        }
        for row in rows(&path, false)? {
            let item = &row["item"];
            let key = item["key"].as_str().ok_or("Witness key")?.to_owned();
            if item["bytes"].as_u64().is_none()
                || item["sha256"].as_str().is_none_or(|s| s.len() != 64)
            {
                return Err("Malformed witnessed body".into());
            }
            match row["outcome"].as_str() {
                Some("invoked") => {
                    if attempts.insert(key.clone(), item.clone()).is_some() {
                        return Err("Duplicate invocation/key in unique-key workload".into());
                    }
                }
                Some("ack" | "ambiguous") => {
                    if attempts.get(&key) != Some(item) || !terminal.insert(key.clone()) {
                        return Err("Terminal witness has no matching unique invocation".into());
                    }
                    if row["outcome"] == "ack" {
                        ack.insert(key, item.clone());
                    }
                }
                _ => return Err("Unknown witness outcome".into()),
            }
        }
    }
    Ok((ack, attempts))
}
pub fn verify_all(lab: &Lab) -> Result<String> {
    let expected = cases(&lab.results)?;
    let before = proof(&lab.results)?;
    let mut passed = 0;
    for (run, _) in expected {
        let dir = lab.results.join("native-state/cases").join(&run);
        let status: Value = state::read_json(&dir.join("case-status.json"))?;
        let (ack, _) = inventory(&dir)?;
        if status["passed"] != true {
            if !ack.is_empty() {
                return Err("Failed case includes ACKs: preserve it and explicitly reconcile; never waive witnesses".into());
            }
            crate::diagnostics::reconcile_no_ack(lab, &run)?;
            continue;
        }
        if ack.is_empty() {
            return Err("Passed case has no ACKs".into());
        }
        let prior = verification_files(&dir)?;
        lab.workload(&["verify", &run])?;
        let new = verification_files(&dir)?
            .difference(&prior)
            .cloned()
            .collect::<Vec<_>>();
        if new.len() != 1 {
            return Err(
                "Full verifier did not publish exactly one distinct invocation capture".into(),
            );
        }
        let p = &new[0];
        let v: Value = state::read_json(p)?;
        if v["passed"] != true
            || v["acknowledged"].as_u64() != Some(ack.len() as u64)
            || v["missing"] != 0
            || v["mismatch"] != 0
        {
            return Err(
                "Native verifier capture disagrees with independent witness inventory".into(),
            );
        }
        passed += 1;
    }
    if passed == 0 || proof(&lab.results)? != before {
        return Err("Source history changed during verification".into());
    }
    Ok(before)
}
pub fn tree_files(root: &Path) -> Result<Value> {
    state::real_tree(root, false)?;
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err("Evidence tree root is not a directory".into());
    }
    fn visit(root: &Path, path: &Path, out: &mut serde_json::Map<String, Value>) -> Result<()> {
        for e in fs::read_dir(path)? {
            let p = e?.path();
            let m = fs::symlink_metadata(&p)?;
            if m.file_type().is_symlink() {
                return Err("Symlink in evidence tree".into());
            }
            if m.is_dir() {
                visit(root, &p, out)?
            } else if m.is_file() {
                out.insert(
                    p.strip_prefix(root)?
                        .to_str()
                        .ok_or("evidence path")?
                        .into(),
                    state::hash_file(&p)?.into(),
                );
            } else {
                return Err("Nonregular evidence tree entry".into());
            }
        }
        Ok(())
    }
    let mut map = serde_json::Map::new();
    visit(root, root, &mut map)?;
    Ok(map.into())
}
pub fn proof(results: &Path) -> Result<String> {
    cases(results)?;
    let mut files = serde_json::Map::new();
    for (run, _) in cases(results)? {
        let dir = results.join("native-state/cases").join(&run);
        inventory(&dir)?;
        for name in [
            "fixture.json",
            "writer.jsonl",
            "multipart.jsonl",
            "case-status.json",
        ] {
            let p = dir.join(name);
            if p.exists() {
                files.insert(format!("{run}/{name}"), state::hash_file(&p)?.into());
            }
        }
    }
    files.insert(
        "expected-cases".into(),
        state::hash_file(&results.join("native-case-inventory.json"))?.into(),
    );
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&files)?)))
}
pub fn seal_case(dir: &Path) -> Result<()> {
    completed_summary(dir)?;
    state::write_json_once(&dir.join("source-seal.json"), &sealed_files(dir)?)
}
fn sealed_files(dir: &Path) -> Result<Value> {
    let mut hashes = serde_json::Map::new();
    for name in [
        "fixture.json",
        "writer.jsonl",
        "writer-done.json",
        "live-reader.jsonl",
        "case-status.json",
    ] {
        hashes.insert(name.into(), state::hash_file(&dir.join(name))?.into());
    }
    for name in ["multipart.jsonl", "multipart-done.json"] {
        let p = dir.join(name);
        if p.exists() {
            hashes.insert(name.into(), state::hash_file(&p)?.into());
        }
    }
    Ok(hashes.into())
}

fn completed_summary(dir: &Path) -> Result<()> {
    let fixture: Value = state::read_json(&dir.join("fixture.json"))?;
    let done: Value = state::read_json(&dir.join("writer-done.json"))?;
    let records = rows(&dir.join("writer.jsonl"), false)?;
    let invoked = records
        .iter()
        .filter(|r| r["outcome"] == "invoked")
        .collect::<Vec<_>>();
    let ack = records.iter().filter(|r| r["outcome"] == "ack").count();
    let ambiguous = records
        .iter()
        .filter(|r| r["outcome"] == "ambiguous")
        .count();
    if done["attempted"].as_u64() != Some(invoked.len() as u64)
        || done["acknowledged"].as_u64() != Some(ack as u64)
        || done["ambiguous"].as_u64() != Some(ambiguous as u64)
        || invoked.len() != ack + ambiguous
    {
        return Err("Writer summary disagrees with complete independent operation journal".into());
    }
    let maximum = fixture["objects"].as_u64().ok_or("Fixture ceiling")?;
    if invoked.is_empty() || invoked.len() as u64 > maximum {
        return Err("Writer corpus exceeds declared ceiling or is empty".into());
    }
    for (id, row) in invoked.iter().enumerate() {
        let expected = format!(
            "cases/{}/object-{id:016x}",
            fixture["run"].as_str().ok_or("Fixture run")?
        );
        if row["item"]["key"] != expected || row["item"]["bytes"] != fixture["payload_bytes"] {
            return Err("Source keys/bytes differ from deterministic corpus contract".into());
        }
    }
    let reads = rows(&dir.join("live-reader.jsonl"), false)?;
    for kind in ["old", "recent"] {
        if !reads
            .iter()
            .any(|r| r["kind"] == kind && r["result"] == "ok")
        {
            return Err("Completed case lacks successful old/recent live-reader coverage".into());
        }
    }
    Ok(())
}

fn verification_files(dir: &Path) -> Result<BTreeSet<std::path::PathBuf>> {
    let mut files = BTreeSet::new();
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("verify-"))
            && p.extension().is_some_and(|x| x == "json")
        {
            state::regular(&p)?;
            files.insert(p);
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_expected_journal_is_not_zero_ack() -> Result<()> {
        let p = state::test_directory("missing-journal")?;
        fs::create_dir_all(p.join("native-state/cases/run-1"))?;
        state::write_json_once(
            &p.join("native-case-inventory.json"),
            &json!({"cases":{"run-1":{"kind":"fault"}}}),
        )?;
        state::write_json_once(
            &p.join("native-state/cases/run-1/fixture.json"),
            &json!({"run":"run-1"}),
        )?;
        assert!(cases(&p).is_err());
        fs::remove_dir_all(p)?;
        Ok(())
    }
    #[test]
    fn stopped_partial_record_rejected() -> Result<()> {
        let p = state::test_directory("partial")?;
        fs::write(p.join("journal"), "{}")?;
        assert!(rows(&p.join("journal"), false).is_err());
        assert!(rows(&p.join("journal"), true)?.is_empty());
        fs::remove_dir_all(p)?;
        Ok(())
    }
}
