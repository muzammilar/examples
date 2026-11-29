use crate::{evidence::*, metrics};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub fn cases(results: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut roots = vec![results.join("cases")];
    for generation in entries(&results.join("retired"))? {
        directory_existing(&generation)?;
        roots.push(generation.join("cases"));
    }
    let mut found = BTreeMap::new();
    let mut resolved = BTreeSet::new();
    for root in roots {
        for path in entries(&root)? {
            directory_existing(&path)?;

            let canonical = path.canonicalize()?;
            ensure!(resolved.insert(canonical), "Case path indexed twice");
            let name = path
                .file_name()
                .unwrap()
                .to_str()
                .context("UTF8 case")?
                .to_owned();
            ensure!(
                found.insert(name.clone(), path).is_none(),
                "Duplicate run ID {name}"
            );
        }
    }
    Ok(found)
}
pub fn matrix(trials: &[Value]) -> Result<Value> {
    type CellKey = (String, String, u64, u64);
    type Observations = Vec<(String, f64)>;
    let mut cells: BTreeMap<CellKey, Observations> = BTreeMap::new();
    for trial in trials {
        if trial["diagnostic_only"] == true
            || trial["kind"] != "healthy"
            || !trial["backend_args"]
                .as_array()
                .is_some_and(|a| a.contains(&json!("-volume.max=48")))
            || trial["correctness"]["passed"] != true
            || trial["controller_complete"] == false
        {
            continue;
        }
        let source = match trial.get("workload_source_manifest_sha256") {
            None | Some(Value::Null) => "",
            Some(value) => {
                let source = value.as_str().context("Non-string workload source hash")?;
                ensure!(!source.is_empty(), "Empty workload source hash");
                source
            }
        };
        ensure!(
            source.is_empty()
                || (source.len() == 64
                    && source
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())),
            "Invalid workload source manifest"
        );
        let historical = if source.is_empty() {
            string(trial, "evidence_lifecycle")?
        } else {
            ""
        };
        let rate = integer(&trial["writer-a"], "acknowledged_keys")? as f64
            / trial["writer-a"]["duration_s"]
                .as_f64()
                .context("Writer duration")?;
        ensure!(rate.is_finite() && rate > 0.0, "Invalid writer rate");
        cells
            .entry((
                source.into(),
                historical.into(),
                integer(trial, "rows")?,
                integer(trial, "batch")?,
            ))
            .or_default()
            .push((string(trial, "run")?.into(), rate));
    }
    let mut result = Vec::new();
    for ((source, historical, keys, batch), rows) in cells {
        let mut values = rows.iter().map(|(_, v)| *v).collect::<Vec<_>>();
        values.sort_by(f64::total_cmp);
        let n = values.len();
        let median = if n % 2 == 1 {
            values[n / 2]
        } else {
            (values[n / 2 - 1] + values[n / 2]) / 2.0
        };
        result.push(json!({"keys":keys,"batch":batch,"workload_source_manifest_sha256":if source.is_empty(){None}else{Some(source)},"source_identity":if historical.is_empty(){"verified-embedded-manifest"}else{"historical-unavailable"},"historical_lifecycle":if historical.is_empty(){None}else{Some(historical)},"runs":rows.iter().map(|(name,_)|name).collect::<Vec<_>>(),"repeats":n,"keys_per_s":{"median":median,"min":values[0],"max":values[n-1]},"scope":"Native writer elapsed time including durable WAL acknowledgement. Different embedded source hashes are separate groups; historical missing source identity is not backfilled and is isolated by lifecycle, not proof of a common revision. No physical cold-read or cross-system claim."}));
    }
    Ok(json!(result))
}
pub fn curate(root: &Path) -> Result<Value> {
    let results = root.join("results");
    let cases = cases(&results)?;
    let mut failures = BTreeMap::<String, Value>::new();
    let mut incomplete = Vec::new();
    for (name, path) in &cases {
        if path.join("case-status.json").exists() {
            let status = load(&path.join("case-status.json"))?;
            if status["passed"] != true {
                let mut status = status;
                if status["pre_input_failure"] == true && validate_pre_input(path, &status).is_err()
                {
                    status["pre_input_failure"] = json!(false);
                    status["classification_error"] =
                        json!("Invalid pre-input failure classification; invoked data may exist");
                }
                status["run"] = json!(name);
                failures.insert(name.clone(), status);
            }
        } else if !path.join("storage-contract.json").exists() && !is_control(path, name)? {
            incomplete.push(json!({"run":name,"reason":"Missing final case status","evidence_lifecycle":path.parent().unwrap().display().to_string()}));
        }
    }
    for path in entries(&results)? {
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("failure-")
        {
            let mut value = load(&path)?;
            let name = string(&value, "run")?.to_owned();
            value["passed"] = json!(false);
            value["controller_failure"] = json!(true);
            failures.insert(name, value);
        }
    }
    let mut trials = Vec::new();
    let mut trial_ids = BTreeSet::new();
    for path in entries(&results)? {
        let filename = path.file_name().unwrap().to_string_lossy();
        if !filename.starts_with("trial-") || !filename.ends_with(".json") {
            continue;
        }
        let mut trial = load(&path)?;
        let name = string(&trial, "run")?.to_owned();
        ensure!(trial_ids.insert(name.clone()), "Duplicate trial receipt");
        let case = cases
            .get(&name)
            .context("Trial has no retained case directory")?;
        trial["evidence_lifecycle"] =
            json!(if case.parent() == Some(results.join("cases").as_path()) {
                "active".into()
            } else {
                case.parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .strip_prefix(&results)?
                    .to_string_lossy()
                    .into_owned()
            });
        let mut captures = serde_json::Map::new();
        for capture in entries(case)? {
            let filename = capture.file_name().unwrap().to_string_lossy();
            if filename.starts_with("cgroup-") && filename.ends_with(".json") {
                captures.insert(filename.into_owned(), load(&capture)?);
            }
        }
        trial["application_cgroup_captures"] = Value::Object(captures);
        for actor in ["a", "b"] {
            for (filename, key) in [
                (format!("done-{actor}.json"), format!("writer-{actor}")),
                (
                    format!("cgroup-writer-{actor}.json"),
                    format!("native-writer-{actor}"),
                ),
            ] {
                if case.join(&filename).exists() {
                    trial[&key] = load(&case.join(filename))?;
                }
            }
        }
        trial["correctness"] = load(&case.join("case-status.json"))?;
        let lifecycle = case.parent().unwrap().parent().unwrap();
        let integrity =
            verify_stopped_case(case).and_then(|_| require_completion(lifecycle, &name));
        if let Err(error) = integrity {
            trial["recorded_correctness"] = trial["correctness"].clone();
            trial["correctness"]["passed"] = json!(false);
            trial["publication_error"] = json!(format!("{error:#}"));
            failures.insert(
                name.clone(),
                json!({"run":name,"passed":false,"evidence_error":format!("{error:#}")}),
            );
        }
        trial["controller_completion"] = json!(if lifecycle
            .join("case-receipts")
            .join(format!("{name}.json"))
            .exists()
        {
            "required-native-receipt"
        } else {
            "historical-unavailable"
        });
        if case.join("fenced-a.json").exists() {
            trial["native_fencing"] = load(&case.join("fenced-a.json"))?;
        }
        trial["sampled_resources"] =
            metrics::resources(&results.join(format!("resources-{name}.jsonl")))?;
        trial["backend_deltas"] = metrics::backend_deltas(&trial["before"], &trial["after"])?;
        let mut allocated = json!({});
        for phase in ["before", "after"] {
            allocated[phase] = json!(
                string(&trial[phase], "allocated_kib")?
                    .split_whitespace()
                    .next()
                    .context("Allocated KiB")?
                    .parse::<u64>()?
                    * 1024
            );
        }
        trial["backend_allocated_bytes"] = allocated;
        if failures.contains_key(&name) {
            trial["controller_complete"] = json!(false);
        }
        trials.push(trial);
    }
    for (name, case) in &cases {
        let status = case.join("case-status.json");
        if status.exists() && load(&status)?["passed"] == true && !trial_ids.contains(name) {
            incomplete.push(
                json!({"run":name,"reason":"Completed native case lacks controller trial receipt"}),
            );
        }
    }
    let collect = |prefix: &str| -> Result<Vec<Value>> {
        let mut list = Vec::new();
        for path in entries(&results)? {
            let name = path.file_name().unwrap().to_string_lossy();
            if name.starts_with(prefix) && name.ends_with(".json") {
                list.push(load(&path)?);
            }
        }
        Ok(list)
    };
    let mut environment = serde_json::Map::new();
    for path in entries(&results)? {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with("environment-") && name.ends_with(".json") {
            environment.insert(
                path.file_stem().unwrap().to_string_lossy().into_owned(),
                load(&path)?,
            );
        }
    }
    let historical = load(&root.join("reports/QUALIFICATION.json"))?;
    let mut report = json!({"slatedb":"0.18.1","depth":3,"backend_contract":load(&root.join("config/backend-contract.json"))?,"matrix":matrix(&trials)?,"trials":trials,"failed_cases":failures.into_values().collect::<Vec<_>>(),"backend_restarts":collect("backend-restart-")?,"cleanup":collect("cleanup-")?,"environment":environment,"limitations":historical["limitations"]});
    report["incomplete_cases"] = json!(incomplete);
    report["qualification_complete"] = json!(
        report["incomplete_cases"].as_array().unwrap().is_empty()
            && !report["failed_cases"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["pre_input_failure"] != true)
    );
    report["reducer_arithmetic"]=json!("Compensated binary-float means; historical replay permits at most 1e-12 relative/absolute float rounding. Counts, statuses, hashes, identities and array order remain exact. Original report is unchanged.");
    report["controller_language"] =
        json!("Rust; offline reduction preserves historical source attribution");
    Ok(report)
}

fn is_control(case: &Path, name: &str) -> Result<bool> {
    let marker = case
        .parent()
        .context("Case parent")?
        .parent()
        .context("Lifecycle root")?
        .join("control-case");
    Ok(marker.exists() && text(&marker)?.trim() == name && case.join("done-a.json").exists())
}
