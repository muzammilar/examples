//! New controller evidence never enters the Python-era performance matrix.
use crate::{Result, history, resources, state};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

fn load(path: &Path) -> Result<Value> {
    state::read_json(path)
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    state::real_tree(path, false)?;
    let mut paths = fs::read_dir(path)?
        .map(|p| p.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}
fn generations(root: &Path) -> Result<Vec<PathBuf>> {
    let results = root.join("results");
    let mut directories = vec![];
    if results.join("native-owner.json").exists() {
        directories.push(results.clone());
    } else {
        for name in [
            "native-owner.json",
            "native-state",
            "native-case-inventory.json",
            "native-tasks",
            "native-local-tasks",
            "native-bootstrap-intent.json",
            "native-teardown-intent.json",
            "native-destroy-intent.json",
            "native-deployment.json",
        ] {
            match fs::symlink_metadata(results.join(name)) {
                Ok(_)=>return Err("Orphan native generation has state/inventory/tasks but no ownership; preserve and reconcile incomplete evidence".into()),
                Err(error)if error.kind()==std::io::ErrorKind::NotFound=>(),Err(error)=>return Err(error.into())
            }
        }
    }
    for directory in entries(&results.join("native-retired"))? {
        if !directory.is_dir() {
            return Err("Native archive is not a real directory".into());
        }
        state::regular(&directory.join("native-owner.json"))?;
        directories.push(directory);
    }
    directories.sort();
    Ok(directories)
}
fn finished_state(directory: &Path, archived: bool) -> Result<()> {
    let cleanup = directory.join("cleanup-complete.json");
    let finalized_archive = archived && cleanup.exists() && load(&cleanup)?["passed"] == true;
    for name in [
        "native-bootstrap-intent.json",
        "native-teardown-intent.json",
        "native-destroy-intent.json",
    ] {
        match fs::symlink_metadata(directory.join(name)) {
            Ok(_) if !finalized_archive || name == "native-bootstrap-intent.json" => {
                return Err(format!(
                    "Incomplete native lifecycle intent blocks publication: {name}"
                )
                .into());
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    for folder in ["native-tasks", "native-local-tasks"] {
        for path in entries(&directory.join(folder))? {
            if path.extension().is_some_and(|v| v == "json") && load(&path)?["state"] != "complete"
            {
                return Err(format!(
                    "Incomplete native task blocks publication: {}",
                    path.display()
                )
                .into());
            }
        }
    }
    Ok(())
}
pub fn summary(root: &Path) -> Result<Value> {
    let mut generations_out = vec![];
    for directory in generations(root)? {
        let owner = load(&directory.join("native-owner.json"))?;
        finished_state(&directory, directory != root.join("results"))?;
        let index = history::cases(&directory)?;
        if index.is_empty() {
            return Err("Native generation has no declared source cases".into());
        }
        let mut complete = true;
        let mut cases = vec![];
        let mut declared = BTreeSet::new();
        for (run, provenance) in index {
            let case = directory.join("native-state/cases").join(&run);
            let fixture = load(&case.join("fixture.json"))?;
            let status = load(&case.join("case-status.json"))?;
            let proof = history::validate_case(&case);
            let (verdict, error) = match proof {
                Ok(value) => (Some(value), None),
                Err(error) => {
                    complete = false;
                    (None, Some(error.to_string()))
                }
            };
            let trial_path = directory.join(format!("native-trial-{run}.json"));
            let trial = if trial_path.exists() {
                Some(load(&trial_path)?)
            } else {
                complete = false;
                None
            };
            if let Some(trial) = &trial
                && (trial["run"] != run
                    || trial["rows"] != fixture["rows"]
                    || trial["batch_entities"] != provenance["batch_entities"])
            {
                return Err("Native trial/source identity or dimensions disagree".into());
            }
            let environment_path = directory.join(format!("native-environment-{run}.json"));
            let environment = if environment_path.exists() {
                Some(load(&environment_path)?)
            } else {
                complete = false;
                None
            };
            let resource_path = directory.join(format!("native-resources-{run}.jsonl"));
            let sampled = if resource_path.exists() {
                Some(resources::summarize(&resource_path)?)
            } else {
                complete = false;
                None
            };
            let counters = trial
                .as_ref()
                .map(|t| resources::reduce_snapshot(&t["before"], &t["after"]))
                .transpose()?;
            let mut artifacts = serde_json::Map::new();
            for name in [
                "source-seal.json",
                "controller-outcome.json",
                "producer-done.json",
                "case-status.json",
                "fixture.json",
            ] {
                let path = case.join(name);
                if path.exists() {
                    artifacts.insert(
                        name.into(),
                        json!({"sha256":state::hash_file(&path)?,"value":load(&path)?}),
                    );
                }
            }
            declared.insert(run.clone());
            let reader_path = case.join("live-reader.jsonl");
            let reader = if reader_path.exists() {
                Some(crate::report::reader_summary(&reader_path)?)
            } else {
                complete = false;
                None
            };
            cases.push(json!({"run":run,"provenance":provenance,"fixture":fixture,"status":status,"independent_journal_proof":verdict,"evidence_error":error,"trial":trial,"environment":environment,"sampled_resources":sampled,"native_counter_diagnostics":counters,"live_reader":reader,"artifacts":artifacts,"producer_journal_sha256":state::hash_file(&case.join("producer.jsonl"))?,"scope":"Native controller migration/recovery evidence; no repeated performance qualification or pooling with historical trials"}));
        }
        for path in entries(&directory)? {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("UTF8 native evidence name")?;
            if let Some(run) = name
                .strip_prefix("native-trial-")
                .and_then(|n| n.strip_suffix(".json"))
                && !declared.contains(run)
            {
                return Err("Native controller trial has no declared source case".into());
            }
        }
        let cleanup_path = directory.join("cleanup-complete.json");
        generations_out.push(json!({"ownership":owner,"cases":cases,"complete_native_body_evidence":complete,"cleanup":if cleanup_path.exists(){Some(load(&cleanup_path)?)}else{None}}));
    }
    let mut outcomes = vec![];
    for directory in generations(root)? {
        for path in entries(&directory)? {
            let name = path
                .file_name()
                .and_then(|p| p.to_str())
                .ok_or("UTF8 native outcome")?;
            if name.ends_with(".json")
                && [
                    "native-fault-",
                    "native-source-progress-",
                    "native-verified-during-outage-",
                    "native-fault-restored-",
                    "native-failure-",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                outcomes.push(json!({"path":path.strip_prefix(root)?.to_str(),"sha256":state::hash_file(&path)?,"value":load(&path)?}));
            }
        }
    }
    Ok(
        json!({"generations":generations_out,"operational_outcomes_including_failures":outcomes,"performance_qualification":"Migration diagnostics only; no new performance winner or historical benchmark pooling.","limits":["Only source identities explicitly captured by each generation are retained; current receipts do not authenticate historical runs.","Resource samples/counter windows are diagnostics, not synchronized whole-cluster peaks or physical I/O latency.","Unavailable snapshots, missing fields and unproven epochs do not become zero-cost measurements.","Single local kind/Docker host, no independent failure-domain, security or power-loss qualification."]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orphan_native_evidence_blocks_publication_instead_of_disappearing() -> Result<()> {
        for marker in ["native-state", "native-case-inventory.json", "native-tasks"] {
            let root = state::test_directory("pinot-orphan-report")?;
            fs::create_dir_all(root.join("results"))?;
            if marker.ends_with(".json") {
                fs::write(root.join("results").join(marker), b"{}")?;
            } else {
                fs::create_dir(root.join("results").join(marker))?;
            }
            assert!(
                summary(&root)
                    .unwrap_err()
                    .to_string()
                    .contains("Orphan native generation")
            );
        }
        Ok(())
    }
    #[test]
    fn pending_tasks_and_lifecycle_intents_are_not_complete_native_evidence() -> Result<()> {
        let root = state::test_directory("pinot-pending-report")?;
        fs::create_dir(root.join("native-tasks"))?;
        let task = root.join("native-tasks/task.json");
        fs::write(&task, b"{\"state\":\"running\"}")?;
        assert!(
            finished_state(&root, false)
                .unwrap_err()
                .to_string()
                .contains("Incomplete native task")
        );
        fs::write(&task, b"{\"state\":\"complete\"}")?;
        finished_state(&root, false)?;
        fs::write(root.join("native-destroy-intent.json"), b"{}")?;
        assert!(
            finished_state(&root, false)
                .unwrap_err()
                .to_string()
                .contains("Incomplete native lifecycle")
        );
        fs::write(root.join("cleanup-complete.json"), b"{\"passed\":true}")?;
        finished_state(&root, true)?;
        assert!(finished_state(&root, false).is_err());
        Ok(())
    }
    #[test]
    fn dangling_owner_is_an_orphan_generation_not_missing_evidence() -> Result<()> {
        let root = state::test_directory("pinot-dangling-report-owner")?;
        fs::create_dir(root.join("results"))?;
        std::os::unix::fs::symlink(root.join("missing"), root.join("results/native-owner.json"))?;
        assert!(
            summary(&root)
                .unwrap_err()
                .to_string()
                .contains("Orphan native generation")
        );
        Ok(())
    }
}
