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
fn writer_ack_count(trial: &Value) -> Result<u64> {
    let count = integer(&trial["writer-a"], "acknowledged_keys")?;
    ensure!(
        count == integer(&trial["correctness"], "a_acknowledged")?
            && count == integer(trial, "rows")?,
        "Benchmark writer count differs from verified source ACKs"
    );
    Ok(count)
}

pub fn matrix(trials: &[Value]) -> Result<Value> {
    #[derive(Eq, Ord, PartialEq, PartialOrd)]
    struct Cell {
        source: String,
        historical: String,
        keys: u64,
        batch: u64,
        backend_uid: String,
        environment: Option<String>,
        isolated_run: Option<String>,
    }
    type Observations = Vec<(String, f64)>;
    let mut cells: BTreeMap<Cell, Observations> = BTreeMap::new();
    for trial in trials {
        if trial["diagnostic_only"] == true
            || trial["kind"] != "healthy"
            || !trial["backend_args"]
                .as_array()
                .is_some_and(|a| a.contains(&json!("-volume.max=48")))
            || trial["correctness"]["passed"] != true
            || trial["controller_complete"] == false
            || trial["benchmark_environment_error"].is_string()
            || ((!trial["before"]["counter_epoch"].is_null()
                || !trial["after"]["counter_epoch"].is_null())
                && trial["backend_deltas"]["counter_epoch_verified"] != true)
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
        let rate = writer_ack_count(trial)? as f64
            / trial["writer-a"]["duration_s"]
                .as_f64()
                .context("Writer duration")?;
        ensure!(rate.is_finite() && rate > 0.0, "Invalid writer rate");
        let run = string(trial, "run")?;
        let backend_uid = trial["backend_pod_uid"].as_str().unwrap_or_default();
        let environment = trial["benchmark_environment_sha256"].as_str();
        let isolated = backend_uid.is_empty() || (environment.is_none() && historical.is_empty());
        cells
            .entry(Cell {
                source: source.into(),
                historical: historical.into(),
                keys: integer(trial, "rows")?,
                batch: integer(trial, "batch")?,
                backend_uid: backend_uid.into(),
                environment: environment.map(str::to_owned),
                isolated_run: isolated.then(|| run.to_owned()),
            })
            .or_default()
            .push((run.into(), rate));
    }
    let mut result = Vec::new();
    for (
        Cell {
            source,
            historical,
            keys,
            batch,
            backend_uid,
            environment,
            isolated_run,
        },
        rows,
    ) in cells
    {
        let mut values = rows.iter().map(|(_, v)| *v).collect::<Vec<_>>();
        values.sort_by(f64::total_cmp);
        let n = values.len();
        let median = if n % 2 == 1 {
            values[n / 2]
        } else {
            (values[n / 2 - 1] + values[n / 2]) / 2.0
        };
        let environment_identity = if isolated_run.is_some() {
            "isolated-unavailable"
        } else if environment.is_some() {
            "matched-recorded-configuration"
        } else {
            "historical-lifecycle-and-backend"
        };
        result.push(json!({
            "keys": keys,
            "batch": batch,
            "workload_source_manifest_sha256": (!source.is_empty()).then_some(source),
            "source_identity": if historical.is_empty() { "verified-embedded-manifest" } else { "historical-unavailable" },
            "historical_lifecycle": (!historical.is_empty()).then_some(historical),
            "backend_pod_uid": backend_uid,
            "benchmark_environment_sha256": environment,
            "environment_identity": environment_identity,
            "runs": rows.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            "repeats": n,
            "keys_per_s": {"median": median, "min": values[0], "max": values[n - 1]},
            "scope": "Native writer elapsed time including durable WAL acknowledgement. Different embedded source hashes are separate groups; historical missing source identity is not backfilled and is isolated by lifecycle, not proof of a common revision. No physical cold-read or cross-system claim."
        }));
    }
    Ok(json!(result))
}

fn environment_digest(environment: &Value, trial: &Value) -> Result<String> {
    let backend = &environment["backend"];
    ensure!(
        string(&backend["metadata"], "uid")? == string(trial, "backend_pod_uid")?,
        "Backend identity changed between environment and trial receipts"
    );
    ensure!(
        environment["workload_source_manifest_sha256"] == trial["workload_source_manifest_sha256"],
        "Workload source differs between environment and trial receipts"
    );
    ensure!(
        backend["spec"]["containers"][0]["args"] == trial["backend_args"],
        "Backend arguments changed between environment and trial receipts"
    );
    let mut nodes = BTreeMap::new();
    for node in environment["nodes"]["items"]
        .as_array()
        .context("Environment nodes")?
    {
        let name = string(&node["metadata"], "name")?;
        let status = &node["status"];
        let identity = json!({"node_info":status["nodeInfo"],"allocatable":status["allocatable"],"capacity":status["capacity"]});
        ensure!(
            nodes.insert(name, identity).is_none(),
            "Duplicate environment node"
        );
    }
    ensure!(!nodes.is_empty(), "Empty environment topology");
    let docker = &environment["docker"];
    let vm: BTreeMap<_, _> = [
        "Architecture",
        "Driver",
        "ID",
        "KernelVersion",
        "MemTotal",
        "NCPU",
        "OperatingSystem",
        "OSType",
        "ServerVersion",
    ]
    .into_iter()
    .map(|key| (key, &docker[key]))
    .collect();
    ensure!(
        vm.values().all(|value| !value.is_null()),
        "Incomplete Docker environment"
    );
    let containers = environment["docker_containers"]
        .as_str()
        .map(|status| {
            status
                .lines()
                .map(|line| {
                    let container: Value = serde_json::from_str(line)?;
                    Ok(string(&container, "ID")?.to_owned())
                })
                .collect::<Result<BTreeSet<_>>>()
        })
        .transpose()?;
    let header = json!({
        "controller": environment["controller_source_manifest"],
        "contract": environment["contract"],
        "cotenancy": environment["cotenancy"],
        "containers": containers,
        "nodes": nodes,
        "docker": vm,
        "backend_spec": backend["spec"],
        "backend_image_id": backend["status"]["containerStatuses"][0]["imageID"],
        "backend_epoch": trial["before"]["counter_epoch"],
        "storage": environment["backend_storage"]
    });
    Ok(hash(serde_json::to_vec(&header)?))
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
        let integrity = verify_stopped_case(case)
            .and_then(|_| require_completion(lifecycle, &name))
            .and_then(|_| {
                if trial["kind"] == "healthy" && trial["diagnostic_only"] != true {
                    writer_ack_count(&trial)?;
                }
                Ok(())
            });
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
        let environment = results.join(format!("environment-{name}.json"));
        trial["benchmark_environment_sha256"] = if environment.try_exists()? {
            match environment_digest(&load(&environment)?, &trial) {
                Ok(digest) => json!(digest),
                Err(error) => {
                    trial["benchmark_environment_error"] = json!(format!("{error:#}"));
                    Value::Null
                }
            }
        } else {
            Value::Null
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_digest_tracks_budgets_and_cotenants_but_ignores_snapshot_noise() {
        let trial = json!({"backend_pod_uid":"pod-a","backend_args":["-volume.max=48"],
            "workload_source_manifest_sha256":"source-a","before":{"counter_epoch":{"container_id":"container-a"}}});
        let original = json!({
            "workload_source_manifest_sha256":"source-a",
            "nodes":{"items":[
                {"metadata":{"name":"worker-1","resourceVersion":"1"},"status":{"nodeInfo":{"kubeletVersion":"v1.37.0"}}},
                {"metadata":{"name":"worker-2"}}
            ]},
            "backend":{"metadata":{"uid":"pod-a"},"spec":{"containers":[{"args":["-volume.max=48"],"resources":{"limits":{"memory":"1Gi"}}}]}},
            "backend_storage":{"pv_uid":"pv-one"},
            "docker":{"Architecture":"aarch64","Driver":"overlayfs","ID":"test","KernelVersion":"1",
                "MemTotal":1024,"NCPU":1,"OperatingSystem":"Linux","OSType":"linux","ServerVersion":"2"},
            "docker_containers":"{\"ID\":\"a\",\"Status\":\"Up 1 second\"}\n{\"ID\":\"b\"}\n",
            "at_ns":0
        });
        let original_digest = environment_digest(&original, &trial).unwrap();
        let mut equivalent = original.clone();
        equivalent["at_ns"] = json!(10);
        equivalent["nodes"]["items"][0]["metadata"]["resourceVersion"] = json!("2");
        equivalent["nodes"]["items"]
            .as_array_mut()
            .unwrap()
            .reverse();
        equivalent["docker_containers"] =
            json!("{\"ID\":\"b\"}\n{\"ID\":\"a\",\"Status\":\"Up 1 minute\"}\n");
        assert_eq!(
            environment_digest(&equivalent, &trial).unwrap(),
            original_digest
        );
        for (field, value) in [
            ("/docker/NCPU", json!(2)),
            (
                "/backend/spec/containers/0/resources/limits/memory",
                json!("2Gi"),
            ),
            ("/backend_storage/pv_uid", json!("replacement")),
            ("/docker_containers", json!("{\"ID\":\"b\"}\n")),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(field).unwrap() = value;
            assert_ne!(
                environment_digest(&changed, &trial).unwrap(),
                original_digest
            );
        }
        let mut changed = original.clone();
        changed["backend"]["metadata"]["uid"] = json!("pod-b");
        assert!(environment_digest(&changed, &trial).is_err());
    }
}
