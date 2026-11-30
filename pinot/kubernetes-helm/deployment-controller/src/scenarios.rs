//! Finite source trials and a separately declared server-only worker outage.
use crate::{
    Result,
    cluster::Lab,
    history,
    resources::{self, Recorder},
    state, tasks,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
pub fn setting(name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n = std::env::var(name).map_or(Ok(default), |s| s.parse::<u64>())?;
    if !(min..=max).contains(&n) {
        return Err(format!("{name} must be {min}..={max}").into());
    }
    Ok(n)
}
fn marker(path: &Path) -> Result<()> {
    state::write_once(path, b"")
}
fn wait_file(lab: &Lab, path: &Path, task: &Path) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        lab.runner.check()?;
        let pod = tasks::status(lab, task)?;
        if path.exists() {
            state::regular(path)?;
            let _: Value = state::read_json(path)?;
            return Ok(());
        }
        if pod["status"]["phase"] == "Succeeded" || pod["status"]["phase"] == "Failed" {
            return Err("Actor exited before its source readiness receipt".into());
        }
        if Instant::now() >= until {
            return Err("Workload readiness deadline".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn latest(case: &Path, prefix: &str) -> Result<Value> {
    let mut found = fs::read_dir(case)?
        .map(|e| e.map(|v| v.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    found.retain(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
            && p.extension().is_some_and(|e| e == "json")
    });
    found.sort();
    state::read_json(found.last().ok_or("Expected native topology capture")?)
}
pub fn redundancy(lab: &Lab, run: &str) -> Result<Value> {
    let case = lab.results.join("native-state/cases").join(run);
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        tasks::workload(lab, &["topology", run])?;
        let view = latest(&case, "externalview-")?;
        let raw = latest(&case, "instances-")?;
        let expected = raw["instances"]
            .as_array()
            .ok_or("Native instances")?
            .iter()
            .filter_map(Value::as_str)
            .filter(|v| v.starts_with("Server_"))
            .collect::<BTreeSet<_>>();
        let segments = view["REALTIME"].as_object().ok_or("Realtime assignment")?;
        if expected.len() == 3
            && !segments.is_empty()
            && segments.values().all(|copies| {
                copies.as_object().is_some_and(|copies| {
                    copies.keys().map(String::as_str).collect::<BTreeSet<_>>() == expected
                        && copies.values().all(|s| s == "ONLINE" || s == "CONSUMING")
                })
            })
        {
            return Ok(
                json!({"segments":segments.len(),"copies_per_segment":3,"native_instances":expected,"at_ns":state::now()?}),
            );
        }
        if Instant::now() >= until {
            return Err("Native three-copy assignment did not recover".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
fn effective(case: &Path) -> Result<()> {
    let value = latest(case, "config-")?;
    let table = &value["REALTIME"];
    if table["upsertConfig"]["mode"] != "FULL"
        || table["upsertConfig"]["comparisonColumns"] != json!(["version"])
        || table["upsertConfig"]["consistencyMode"] != "SYNC"
        || table["segmentsConfig"]["replicasPerPartition"] != "3"
        || table["tableIndexConfig"]["segmentPartitionConfig"]["columnPartitionMap"]["order_id"]["numPartitions"]
            != 3
    {
        return Err("Effective native upsert/replication/partition contract differs".into());
    }
    Ok(())
}
pub fn trial(lab: &Lab, kind: &str, rows: u64, batch: u64) -> Result<String> {
    if !(1..=1000000).contains(&rows)
        || !(1..=2048).contains(&batch)
        || kind == "worker-loss" && rows <= batch
    {
        return Err("Source bounds/fault gate require input beyond the first batch".into());
    }
    let owner = lab.ready()?;
    let text = lab.run(
        "docker",
        &["exec", &lab.workers[0], "df", "-Pk", "/var"],
        None,
        30,
    )?;
    let free = text
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .ok_or("Native disk availability")?
        .parse::<u64>()?
        * 1024;
    if free < 8 * 1024u64.pow(3) + rows * 8192 {
        return Err("Insufficient bounded disk reserve before source input".into());
    }
    let run = tasks::workload(lab, &["init", &rows.to_string()])?
        .trim()
        .to_owned();
    history::valid_run(&run)?;
    history::register(lab, &run, kind, rows, batch)?;
    let case = lab.results.join("native-state/cases").join(&run);
    let f = history::fixture(&case)?;
    let mut paused: Option<Value> = None;
    let mut actors = Vec::<PathBuf>::new();
    let mut recorder = None;
    let result = (|| -> Result<history::Witness> {
        let topic = tasks::launch(
            lab,
            &format!("topic-{run}"),
            &[
                "--bootstrap-server",
                "kafka:9092",
                "--create",
                "--topic",
                &f.topic,
                "--partitions",
                "3",
                "--replication-factor",
                "1",
            ],
            &[("KAFKA_HEAP_OPTS", "-Xms64m -Xmx256m".into())],
            Some(("kafka", &["/opt/kafka/bin/kafka-topics.sh"])),
        )?;
        tasks::finish(lab, &topic, 120)?;
        tasks::workload(lab, &["setup", &run])?;
        tasks::workload(lab, &["topology", &run])?;
        effective(&case)?;
        let environment = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"source":crate::source::controller_source(&lab.root)?,"inputs":owner["inputs"],"image":owner["image"],"imports":state::read_json::<Value>(&lab.results.join("native-imports.json"))?,"docker_vm":lab.json("docker",&["info","--format","{{json .}}"],30)?,"cotenancy":lab.run("docker",&["ps","--all","--no-trunc","--format","{{json .}}"],None,30)?,"batch_entities":batch,"pause_ms":0,"scope":"Native controller migration diagnostics; no new historical-matrix member or qualified performance comparison"});
        state::write_json_once(
            &lab.results.join(format!("native-environment-{run}.json")),
            &environment,
        )?;
        let before = resources::snapshot(lab)?;
        recorder = Some(Recorder::start(lab, &run)?);
        let reader = if kind == "healthy" {
            let task = tasks::launch(lab, &format!("reader-{run}"), &["watch", &run], &[], None)?;
            actors.push(task.clone());
            let receipt: Value = state::read_json(&task)?;
            lab.kube(
                &[
                    "wait",
                    "--for=condition=Ready",
                    &format!("pod/{}", receipt["name"].as_str().ok_or("reader name")?),
                    "--timeout=120s",
                ],
                None,
                130,
            )?;
            marker(&case.join("release-producer"))?;
            Some(task)
        } else {
            None
        };
        let producer = tasks::launch(
            lab,
            &format!("producer-{run}"),
            &["produce", &run],
            &[
                ("PRODUCER_BATCH_ROWS", batch.to_string()),
                ("PRODUCER_PAUSE_MS", "0".into()),
            ],
            None,
        )?;
        actors.push(producer.clone());
        wait_file(lab, &case.join("producer-ready.json"), &producer)?;
        let reader = if let Some(task) = reader {
            task
        } else {
            let task = tasks::launch(lab, &format!("reader-{run}"), &["watch", &run], &[], None)?;
            actors.push(task.clone());
            wait_file(lab, &case.join("reader-ready.json"), &task)?;
            task
        };
        let mut outage_start = 0u64;
        let mut began = None;
        if kind == "worker-loss" {
            let initial = redundancy(lab, &run)?;
            let pods: Value =
                serde_json::from_str(&lab.kube(&["get", "pods", "-o", "json"], None, 30)?)?;
            let target = pods["items"]
                .as_array()
                .ok_or("Native pods")?
                .iter()
                .find(|p| {
                    p["metadata"]["labels"]["component"] == "server"
                        && p["spec"]["nodeName"] != lab.workers[0]
                })
                .ok_or("Server-only fault worker")?["spec"]["nodeName"]
                .as_str()
                .ok_or("Fault worker")?
                .to_owned();
            if !lab.workers.contains(&target)
                || pods["items"].as_array().ok_or("pods")?.iter().any(|p| {
                    p["spec"]["nodeName"] == target
                        && p["metadata"]["labels"]["component"] != "server"
                })
            {
                return Err("Fault worker holds another required namespace role".into());
            }
            let intent = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"target":owner["nodes"][&target],"worker":target,"initial":initial,"requested_at_ns":state::now()?});
            state::write_json_once(&case.join("fault-intent.json"), &intent)?;
            paused = Some(intent.clone());
            let id = intent["target"]["Id"]
                .as_str()
                .ok_or("Immutable worker ID")?;
            lab.run("docker", &["pause", id], None, 30)?;
            let native = lab.json("docker", &["inspect", id], 30)?;
            if native[0]["State"]["Paused"] != true {
                return Err("Native worker pause did not occur".into());
            }
            outage_start = state::now()?.try_into()?;
            began = Some(Instant::now());
            state::write_json_once(
                &case.join("fault.json"),
                &json!({"intent":intent,"state":native[0]["State"],"at_ns":outage_start}),
            )?;
            marker(&case.join("release-producer"))?;
        }
        tasks::finish(lab, &producer, 240)?;
        actors.retain(|p| p != &producer);
        if paused.is_some() {
            tasks::workload(lab, &["verify", &run])?;
            state::write_json_once(
                &case.join("verified-during-outage.json"),
                &json!({"passed":true,"at_ns":state::now()?}),
            )?;
            while began.is_some_and(|s| s.elapsed() < Duration::from_secs(45)) {
                lab.runner.check()?;
                std::thread::sleep(Duration::from_millis(100));
            }
            let intent = paused.as_ref().ok_or("Fault intent")?;
            let id = intent["target"]["Id"].as_str().ok_or("Worker ID")?;
            if lab.json("docker", &["inspect", id], 30)?[0]["State"]["Paused"] != true {
                return Err("Worker resumed before outage proof".into());
            }
            let progress = history::outage(
                &case.join("producer.jsonl"),
                outage_start,
                state::now()?.try_into()?,
            )?;
            state::write_json_once(&case.join("source-progress.json"), &progress)?;
            restore(lab, &case, intent)?;
            paused = None;
        }
        let recovered = redundancy(lab, &run)?;
        tasks::workload(lab, &["verify", &run])?;
        tasks::workload(lab, &["benchmark", &run])?;
        marker(&case.join("stop-reader"))?;
        tasks::finish(lab, &reader, 120)?;
        actors.retain(|p| p != &reader);
        let after = resources::snapshot(lab)?;
        let witness = history::inventory(&case)?;
        let trial = json!({"run":run,"kind":kind,"rows":rows,"batch_entities":batch,"diagnostic_only":true,"generation":owner["generation"],"before":before,"after":after,"redundancy":recovered});
        state::write_json_once(
            &lab.results.join(format!("native-trial-{run}.json")),
            &trial,
        )?;
        state::write_json_once(
            &case.join("case-status.json"),
            &json!({"passed":true,"kind":kind,"rows":rows,"batch_entities":batch}),
        )?;
        Ok(witness)
    })();
    let restoration = paused
        .as_ref()
        .map_or(Ok(()), |intent| restore(lab, &case, intent));
    for name in ["release-producer", "stop-reader"] {
        let _ = marker(&case.join(name));
    }
    let collected = recorder.map_or(Ok(()), Recorder::finish);
    if let Err(ref e) = result {
        let _ = state::write_json_once(
            &case.join("case-status.json"),
            &json!({"passed":false,"kind":kind,"error":e.to_string(),"unresolved_tasks":actors}),
        );
    }
    let passed = result.is_ok() && restoration.is_ok() && collected.is_ok();
    state::write_json_once(
        &case.join("controller-outcome.json"),
        &json!({"action_passed":passed,"case_error":result.as_ref().err().map(|e|e.to_string()),"restoration_error":restoration.as_ref().err().map(|e|e.to_string()),"resource_capture_error":collected.as_ref().err().map(|e|e.to_string())}),
    )?;
    let witness = result?;
    restoration?;
    collected?;
    history::seal_case(&case)?;
    history::validate_case_with_witness(&case, &witness)?;
    Ok(run)
}
fn restore(lab: &Lab, case: &Path, intent: &Value) -> Result<()> {
    lab.bind(intent)?;
    let target = &intent["target"];
    let id = target["Id"].as_str().ok_or("Immutable fault worker ID")?;
    if id.len() != 64
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || target["Labels"]["io.x-k8s.kind.cluster"] != lab.cluster
    {
        return Err("Fault restoration target is not an owned kind worker".into());
    }
    let inspect = || -> Result<Value> {
        let output = lab.output("docker", &["inspect", id], None, 15, true)?;
        let values: Value = serde_json::from_str(&crate::process::success(
            output,
            "inspect fault restoration target",
        )?)?;
        if values.as_array().is_none_or(|a| a.len() != 1)
            || !crate::cluster::same_node(&crate::cluster::node_identity(&values[0]), target)?
        {
            return Err("Fault worker identity was replaced; refuse unpause".into());
        }
        Ok(values[0].clone())
    };
    let before = inspect()?;
    let result = (|| -> Result<Value> {
        if before["State"]["Paused"] == true {
            crate::process::success(
                lab.output("docker", &["unpause", id], None, 30, true)?,
                "restore exact paused worker",
            )?;
        }
        let after = inspect()?;
        if after["State"]["Paused"] != false {
            return Err("Worker remains paused".into());
        }
        Ok(after)
    })();
    state::write_json_once(
        &case.join(format!("fault-restoration-{}.json", state::now()?)),
        &json!({"intent":intent,"passed":result.is_ok(),"before":before["State"],"after":result.as_ref().ok().map(|v|v["State"].clone()),"error":result.as_ref().err().map(|e|e.to_string())}),
    )?;
    result.map(|_| ())
}
pub fn benchmark(lab: &Lab) -> Result<()> {
    let repeats = setting("REPEATS", 3, 1, 10)?;
    let small = setting("SMALL_ROWS", 1000, 1, 1000000)?;
    let rows = setting("ROWS", 100000, 1, 1000000)?;
    lab.ready()?;
    history::verify_all(lab)?;
    for _ in 0..repeats {
        for (rows, batch) in [(small, 1), (small, 128), (rows, 128)] {
            trial(lab, "healthy", rows, batch)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn insufficient_fault_input_is_rejected_before_any_native_query() -> Result<()> {
        let root = state::test_directory("fault-input")?;
        let lab = crate::cluster::fixture(root)?;
        assert!(trial(&lab, "worker-loss", 128, 128).is_err());
        assert!(!lab.root.join("calls").exists());
        assert!(!lab.results.join("native-case-inventory.json").exists());
        fs::remove_dir_all(lab.root)?;
        Ok(())
    }
}
