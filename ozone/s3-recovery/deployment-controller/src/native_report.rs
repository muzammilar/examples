//! Current native generations are deliberately separate from the historical
//! Python-era qualification and its original source identity.
use crate::{Result, history, resources, state};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
fn generations(root: &Path) -> Result<Vec<PathBuf>> {
    let results = root.join("results");
    let mut dirs = Vec::new();
    if results.join("native-ownership.json").exists() {
        dirs.push(results.clone());
    } else {
        for name in [
            "native-ownership.json",
            "native-state",
            "native-case-inventory.json",
            "native-header.json",
            "native-tasks",
            "native-bootstrap-created.json",
            "native-image-source.sha256",
            "native-control-case",
            "native-verified-teardown",
            "bootstrap-intent.json",
            "configuration-intent.json",
            "teardown-intent.json",
        ] {
            match fs::symlink_metadata(results.join(name)) {
                Ok(_)=>return Err("Orphan native generation: active state/receipts exist without native ownership; preserve and reconcile incomplete evidence".into()),
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                Err(e)=>return Err(e.into()),
            }
        }
    }
    let retired = results.join("native-retired");
    if retired.exists() {
        state::real_tree(&retired, false)?;
        for e in fs::read_dir(retired)? {
            let p = e?.path();
            state::real_tree(&p, false)?;
            if !p.is_dir() {
                return Err("Non-directory native generation archive".into());
            }
            dirs.push(p);
        }
    }
    dirs.sort();
    Ok(dirs)
}
pub fn summary(root: &Path) -> Result<Value> {
    let mut runs = Vec::new();
    for directory in generations(root)? {
        let owner: Value = state::read_json(&directory.join("native-ownership.json"))?;
        let index = history::cases(&directory);
        let mut cases = Vec::new();
        let mut witnessed_ack = 0usize;
        let mut complete = index.is_ok();
        let evidence_error = index.as_ref().err().map(|e| e.to_string());
        let recorded: Value = state::read_json(&directory.join("native-case-inventory.json"))?;
        for (run, provenance) in recorded["cases"]
            .as_object()
            .ok_or("Expected native case inventory")?
        {
            history::valid_run(run)?;
            let case = directory.join("native-state/cases").join(run);
            let (status, fixture): (Value, Value) = (
                state::read_json(&case.join("case-status.json"))?,
                state::read_json(&case.join("fixture.json"))?,
            );
            let parsed = history::inventory(&case);
            if parsed.is_err() {
                complete = false;
            }
            let ack = parsed.map(|v| v.0).unwrap_or_default();
            witnessed_ack += ack.len();
            let outcome_path = case.join("controller-outcome.json");
            let outcome: Value = if outcome_path.exists() {
                state::read_json(&outcome_path)?
            } else {
                json!({"action_passed":false,"unavailable":"No final controller outcome"})
            };
            if status["passed"] != true || outcome["action_passed"] != true {
                complete = false;
            }
            let mut captures = Vec::new();
            for e in fs::read_dir(&case)? {
                let p = e?.path();
                state::regular(&p)?;
                let name = p
                    .file_name()
                    .ok_or("case file")?
                    .to_str()
                    .ok_or("case name")?;
                if name.starts_with("verify-") && name.ends_with(".json") {
                    captures.push(p);
                }
            }
            captures.sort();
            let verified: Option<Value> =
                captures.last().map(|p| state::read_json(p)).transpose()?;
            if verified.as_ref().is_none_or(|v| {
                v["passed"] != true || v["acknowledged"].as_u64() != Some(ack.len() as u64)
            }) {
                complete = false;
            }
            cases.push(json!({"run":run,"provenance":provenance,"fixture":fixture,"status":status,"controller_outcome":outcome,"source_seal":if case.join("source-seal.json").exists(){Some(state::read_json::<Value>(&case.join("source-seal.json"))?)}else{None},"writer_done":if case.join("writer-done.json").exists(){Some(state::read_json::<Value>(&case.join("writer-done.json"))?)}else{None},"last_full_verification":verified,"source_progress":if case.join("source-progress.json").exists(){Some(state::read_json::<Value>(&case.join("source-progress.json"))?)}else{None},"journal_sha256":state::hash_file(&case.join("writer.jsonl"))?}));
        }
        let cleanup = directory.join("cleanup-complete.json");
        runs.push(json!({"generation":owner["generation"],"docker_endpoint":owner["docker_endpoint"],"checkout_root":owner["root"],"workload_image":owner["workload_image"],"build_inputs":owner["inputs"],"controller_source":owner["controller_source"],"cases":cases,"complete_native_body_evidence":complete,"evidence_error":evidence_error,"witnessed_unique_acknowledgements":witnessed_ack,"cleanup":if cleanup.exists(){Some(state::read_json::<Value>(&cleanup)?)}else{None},"scope":"Case evidence only; no new repeated throughput comparison, power-loss or unrun fault qualification"}));
    }
    let mut samples = Vec::new();
    let mut operations = Vec::new();
    for e in fs::read_dir(root.join("results"))? {
        let p = e?.path();
        let name = p
            .file_name()
            .ok_or("resource filename")?
            .to_str()
            .ok_or("UTF8 resource")?;
        if name.ends_with(".json")
            && (name.starts_with("native-replica-summary-")
                || name.starts_with("native-metadata-rolling-restart-")
                || name.starts_with("native-current-verification-io-")
                || name.starts_with("native-configuration-correction-")
                || name.starts_with("native-configuration-completed-"))
        {
            let raw: Value = state::read_json(&p)?;
            let reduced = if name.starts_with("native-current-verification-io-") {
                resources::native_io(&raw)?
            } else {
                raw
            };
            operations.push(json!({"path":p.strip_prefix(root)?.to_str(),"sha256":state::hash_file(&p)?,"result":reduced}));
        }
        if name.starts_with("native-resource-") && name.ends_with(".jsonl") {
            samples.push(json!({"path":p.strip_prefix(root)?.to_str(),"sha256":state::hash_file(&p)?,"summary":resources::summarize(&p)?}));
        }
    }
    Ok(
        json!({"generations":runs,"resource_diagnostics":samples,"operational_outcomes_including_failures":operations,"unmeasured":["Host Rust controller CPU/memory","Isolated compression CPU cost","Physical device latency and queue depth","Independent-host/failure-domain behavior"],"performance_qualification":"No new performance winner: migration checks and recovery observations are diagnostics."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orphan_native_evidence_is_never_silently_omitted() -> Result<()> {
        for name in [
            "native-state",
            "native-case-inventory.json",
            "native-tasks",
            "native-header.json",
            "native-bootstrap-created.json",
            "native-image-source.sha256",
            "native-control-case",
            "native-verified-teardown",
            "bootstrap-intent.json",
            "configuration-intent.json",
            "teardown-intent.json",
        ] {
            let root = state::test_directory("orphan-report")?;
            let results = root.join("results");
            fs::create_dir(&results)?;
            if name.ends_with(".json") {
                fs::write(results.join(name), b"{}")?;
            } else {
                fs::create_dir(results.join(name))?;
            }
            assert!(
                summary(&root)
                    .unwrap_err()
                    .to_string()
                    .contains("Orphan native generation")
            );
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
    #[test]
    fn dangling_native_owner_is_not_an_absent_generation() -> Result<()> {
        let root = state::test_directory("dangling-owner-report")?;
        fs::create_dir(root.join("results"))?;
        std::os::unix::fs::symlink(
            root.join("missing"),
            root.join("results/native-ownership.json"),
        )?;
        assert!(
            summary(&root)
                .unwrap_err()
                .to_string()
                .contains("Orphan native generation")
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
