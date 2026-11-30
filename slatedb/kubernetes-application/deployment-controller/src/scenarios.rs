use crate::workload_limits;
use crate::{evidence::*, pods::*};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
const PAYLOAD_BYTES: usize = 1024;

fn epoch(lab: &Lab) -> Result<Value> {
    let state = lab.document(&["get", "pod", "object-store-0", "-o", "json"])?;
    let rows = state["status"]["containerStatuses"]
        .as_array()
        .context("Backend container status")?
        .iter()
        .filter(|v| v["name"] == "object-store")
        .collect::<Vec<_>>();
    ensure!(rows.len() == 1, "Expected one object-store container");
    let row = rows[0];
    Ok(
        json!({"pod_uid":state["metadata"]["uid"],"container_id":row["containerID"],"started_at":row["state"]["running"]["startedAt"],"restart_count":row["restartCount"]}),
    )
}
pub fn snapshot(lab: &Lab) -> Result<Value> {
    let mut value = json!({"counter_epoch":epoch(lab)?});
    for name in ["cpu.stat", "memory.current", "memory.peak", "io.stat"] {
        value[name] = json!(
            lab.kube(
                &[
                    "exec",
                    "object-store-0",
                    "--",
                    "cat",
                    &format!("/sys/fs/cgroup/{name}")
                ],
                ""
            )? + "\n"
        );
    }
    value["allocated_kib"] =
        json!(lab.kube(&["exec", "object-store-0", "--", "du", "-sk", "/data"], "")? + "\n");
    value["at_ns"] = json!(u64::try_from(now())?);
    value["counter_epoch_after_capture"] = epoch(lab)?;
    Ok(value)
}
struct Sampler {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}
impl Sampler {
    fn start(lab: &Lab, name: &str) -> Result<Self> {
        let path = lab.results.join(format!("resources-{name}.jsonl"));
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let lab = lab.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                for node in [WORKER, SECOND] {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let observation = (|| -> Result<Value> {
                        lab.guard_kubeconfig()?;
                        let tool = lab.root.join(".build/bin/kubectl");
                        let config = lab.kubeconfig();
                        let output = lab.native.run(
                            &[
                                tool.to_str().unwrap(),
                                "--kubeconfig",
                                config.to_str().unwrap(),
                                "--context",
                                CONTEXT,
                                "-n",
                                "slatedb-lab",
                                "get",
                                "--raw",
                                &format!("/api/v1/nodes/{node}/proxy/stats/summary"),
                            ],
                            "",
                            8,
                        )?;
                        let full: Value = serde_json::from_str(&output)?;
                        let pods = full["pods"]
                            .as_array()
                            .context("Kubelet Pod samples")?
                            .iter()
                            .filter(|p| p["podRef"]["namespace"] == "slatedb-lab")
                            .collect::<Vec<_>>();
                        Ok(json!({"at_ns":u64::try_from(now())?,"node":node,"pods":pods}))
                    })();
                    let row = match observation {
                        Ok(row) => row,
                        Err(e) => {
                            json!({"at_ns":u64::try_from(now())?,"node":node,"error":e.to_string()})
                        }
                    };
                    writeln!(file, "{row}")?;
                    file.flush()?;
                }
                for _ in 0..10 {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            file.sync_all()?;
            Ok(())
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
    fn close(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("Resource sampler panicked"))??;
        }
        Ok(())
    }
}
impl Drop for Sampler {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
pub fn source_identity(lab: &Lab) -> Result<String> {
    let mut expected = None;
    for node in [WORKER, SECOND] {
        let name = format!("source-{}", now());
        lab.pod(&name, &["source"], node)?;
        let manifest = lab.finish(&name)?;
        let digest = require_workload_source(&lab.root, &manifest)?;
        if let Some(prior) = &expected {
            ensure!(
                prior == &digest,
                "Workload source manifests differ between owned workers"
            );
        }
        expected = Some(digest);
        lab.remove_pod(&name)?;
    }
    let digest = expected.unwrap();
    lab.save(&format!("source-validation-{}.json", now()), &json!({"passed":true,"local_workload_manifest_sha256":digest,"nodes":load(&lab.results.join("cluster-owner.json"))?,"scope":"Fresh source-mode Pod outputs matched local tracked build inputs on both owned workers; does not requalify historical runs"}))?;
    Ok(digest)
}
fn stop_file(case: &Path, role: &str) -> Result<()> {
    seal(&case.join(format!("stop-{role}")), b"")
}
pub fn trial(
    lab: &Lab,
    rows: u64,
    batch: u64,
    kind: &str,
    diagnostic_only: bool,
) -> Result<String> {
    workload_limits::validate(rows, PAYLOAD_BYTES, batch)?;
    lab.owner()?;
    let df = lab.kube(&["exec", "object-store-0", "--", "df", "-Pk", "/data"], "")?;
    let available = df
        .lines()
        .nth(1)
        .context("Filesystem capacity")?
        .split_whitespace()
        .nth(3)
        .context("Free filesystem bytes")?
        .parse::<u64>()?
        * 1024;
    ensure!(
        available >= 8 * 1024u64.pow(3) + rows * PAYLOAD_BYTES as u64 * 3,
        "Insufficient shared-VM disk reserve; no source input started"
    );
    let source = source_identity(lab)?;
    let name = lab.workload(&[
        "init",
        &rows.to_string(),
        &PAYLOAD_BYTES.to_string(),
        &batch.to_string(),
    ])?;
    run_name(&name)?;
    receipt_case(&lab.results, &name, kind)?;
    let case = lab.results.join("cases").join(&name);
    let backend = lab.document(&["get", "pod", "object-store-0", "-o", "json"])?;
    let environment = json!({
        "diagnostic_only":diagnostic_only,
        "controller_source_manifest":source_manifest(&lab.root)?,
        "nodes":lab.document(&["get","nodes","-o","json"])?,
        "docker":serde_json::from_str::<Value>(&lab.run(&["docker","info","--format","{{json .}}"])?)?,
        "contract":load(&lab.root.join("config/backend-contract.json"))?,
        "workload_source_manifest_sha256":source,
        "backend":backend,
        "backend_storage":backend_storage(lab, &backend)?,
        "cotenancy":"Owned kind lab; independent reader/controller/sampler active; prior case prefixes retained. One shared Docker VM, no independent hosts. Actual Docker inventory is recorded separately.",
        "docker_containers":lab.run(&["docker","ps","--format","{{json .}}"])?,
        "at_ns":u64::try_from(now())?
    });
    lab.save(&format!("environment-{name}.json"), &environment)?;
    let writer = format!("writer-{name}");
    let reader = format!("reader-{name}");
    let successor = format!("successor-{name}");
    let before = snapshot(lab)?;
    let mut sampler = Sampler::start(lab, &name)?;
    let mut fault_identity: Option<Value> = None;
    let outcome = (|| -> Result<()> {
        lab.pod(&writer, &["writer", &name, "a", "stay"], SECOND)?;
        lab.wait_file(&case.join("opened-a.json"), Some(&writer))?;
        lab.pod(&reader, &["watch", &name], WORKER)?;
        lab.wait_file(&case.join("reader-visible.json"), Some(&reader))?;
        if kind == "fencing" {
            ensure!(
                !case.join("done-a.json").exists(),
                "Original writer exhausted before fault"
            );
            let prior: Value = serde_json::from_str(&lab.run(&["docker", "inspect", SECOND])?)?;
            let identity = prior[0].clone();
            ensure!(
                identity["Id"] == load(&lab.results.join("cluster-owner.json"))?[SECOND],
                "Fault target differs from owned node receipt"
            );
            save(
                &case.join("fault-intent.json"),
                &json!({"node":identity,"operation":"pause","created_ns":u64::try_from(now())?}),
            )?;
            fault_identity = Some(identity.clone());
            lab.run(&["docker", "pause", string(&identity, "Id")?])?;
            let native: Value = serde_json::from_str(&lab.run(&["docker", "inspect", SECOND])?)?;
            ensure!(
                native[0]["State"]["Paused"] == true,
                "Native writer worker was not paused"
            );
            lab.save(&format!("fault-{name}.json"),&json!({"type":"whole owned writer worker paused","node":SECOND,"at_ns":u64::try_from(now())?,"native_state":native[0]["State"]}))?;
            lab.pod(&successor, &["writer", &name, "b", "stay"], WORKER)?;
            lab.wait_file(&case.join("opened-b.json"), Some(&successor))?;
            seal(&case.join("expect-fenced-a"), b"")?;
            restore_fault(lab, &case, fault_identity.as_ref().unwrap())?;
            fault_identity = None;
            lab.actor_exit(&writer, &case, "writer-a")?;
            lab.wait_file(&case.join("done-b.json"), Some(&successor))?;
            lab.wait_file(&case.join("reader-b-visible.json"), Some(&reader))?;
            stop_file(&case, "b")?;
            lab.actor_exit(&successor, &case, "writer-b")?;
        } else {
            ensure!(kind == "healthy", "Unknown scenario");
            lab.wait_file(&case.join("done-a.json"), Some(&writer))?;
            stop_file(&case, "a")?;
            lab.actor_exit(&writer, &case, "writer-a")?;
        }
        stop_file(&case, "reader")?;
        lab.actor_exit(&reader, &case, "live-reader")?;
        println!("{}", lab.workload(&["finalize", &name, kind])?);
        let stats: Value = serde_json::from_str(&lab.workload(&["stats", &name])?)?;
        let backend = lab.document(&["get", "pod", "object-store-0", "-o", "json"])?;
        lab.save(&format!("trial-{name}.json"),&json!({"run":name,"kind":kind,"diagnostic_only":diagnostic_only,"rows":rows,"batch":batch,"workload_source_manifest_sha256":source,"before":before,"after":snapshot(lab)?,"objects":stats,"backend_pod_uid":backend["metadata"]["uid"],"backend_args":backend["spec"]["containers"][0]["args"]}))?;
        Ok(())
    })();
    let mut cleanup = Vec::new();
    if let Some(identity) = &fault_identity {
        if let Err(e) = restore_fault(lab, &case, identity) {
            cleanup.push(e.to_string());
        }
    }
    if let Err(e) = sampler.close() {
        cleanup.push(e.to_string());
    }
    for role in ["a", "b", "reader"] {
        if let Err(e) = stop_file(&case, role) {
            cleanup.push(e.to_string());
        }
    }
    if outcome.is_err() || !cleanup.is_empty() {
        let reason = outcome
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_else(|| "Scenario cleanup failed".into());
        lab.save(&format!("failure-{name}.json"),&json!({"run":name,"error":reason,"at_ns":u64::try_from(now())?,"cleanup_errors":cleanup}))?;
        anyhow::bail!("Scenario {name} failed: {reason}; preserve evidence")
    }
    save(
        &case.join("controller-complete.json"),
        &json!({"passed":true,"run":name}),
    )?;
    Ok(name)
}
pub fn reconcile_pre_input(lab: &Lab, name: &str) -> Result<()> {
    lab.owner()?;
    run_name(name)?;
    let case = lab.results.join("cases").join(name);
    ensure!(
        read(&case.join("a.jsonl"))?.is_empty() && !case.join("opened-a.json").exists(),
        "Not a pre-input failure; reconcile every invoked/ACKed body"
    );
    let pod = format!("writer-{name}");
    let state = lab.document(&["get", "pod", &pod, "-o", "json"])?;
    ensure!(
        state["status"]["phase"] == "Failed",
        "Writer has not actually failed"
    );
    lab.save(&format!("pre-input-pod-{name}.json"), &state)?;
    seal(
        &lab.results.join(format!("pre-input-pod-{name}.log")),
        lab.kube(&["logs", &pod], "")?.as_bytes(),
    )?;
    save(
        &case.join("case-status.json"),
        &json!({"passed":false,"pre_input_failure":true,"acknowledged":0,"invoked_user_mutations":0,"scope":"Native manifest initialization failed before database open; empty source journal preserved. Not a passing benchmark."}),
    )
}
pub fn execute(lab: &Lab, action: &str) -> Result<()> {
    let (rows, batch) = if matches!(action, "benchmark" | "failover") {
        let rows = setting("ROWS", 100000, 1, workload_limits::MAX_ROWS)?;
        let batch = setting("BATCH_SIZE", 128, 1, rows)?;
        workload_limits::validate(rows, PAYLOAD_BYTES, batch)?;
        (rows, batch)
    } else {
        (1000, 128)
    };
    lab.owner()?;
    lab.verify_all()?;
    match action {
        "smoke" => {
            trial(lab, rows, batch, "healthy", true)?;
        }
        "benchmark" => {
            for _ in 0..3 {
                for (rows, batch) in [(1000, 1), (1000, 128), (rows, batch)] {
                    trial(lab, rows, batch, "healthy", false)?;
                }
            }
        }
        "failover" => {
            trial(lab, rows, batch, "fencing", false)?;
        }
        "backend-restart" => {
            let before = lab.document(&["get", "pod", "object-store-0", "-o", "json"])?;
            let before_storage = backend_storage(lab, &before)?;
            let receipt = format!("backend-restart-{}", unique());
            lab.save(
                &format!("backend-storage-{receipt}-before.json"),
                &before_storage,
            )?;
            lab.kube(&["delete", "pod", "object-store-0", "--wait=true"], "")?;
            lab.kube(
                &[
                    "rollout",
                    "status",
                    "statefulset/object-store",
                    "--timeout=180s",
                ],
                "",
            )?;
            let after = lab.document(&["get", "pod", "object-store-0", "-o", "json"])?;
            let after_storage = backend_storage(lab, &after)?;
            lab.save(
                &format!("backend-storage-{receipt}-after.json"),
                &after_storage,
            )?;
            ensure!(
                before["metadata"]["uid"] != after["metadata"]["uid"],
                "No actual backend Pod replacement"
            );
            ensure!(
                before_storage == after_storage,
                "Backend persistent storage identity or /data mount changed"
            );
            lab.verify_all()?;
            lab.save(&format!("{receipt}.json"),&json!({"old_uid":before["metadata"]["uid"],"new_uid":after["metadata"]["uid"],"storage_before":before_storage,"storage_after":after_storage,"scope":"Quiescent retained-PVC/PV identity and /data mount restart with complete exact readback, not live backend outage availability"}))?;
        }
        _ => anyhow::bail!("Unknown scenario"),
    };
    Ok(())
}
fn backend_storage(lab: &Lab, pod: &Value) -> Result<Value> {
    let pvc = lab.document(&["get", "pvc", "data-object-store-0", "-o", "json"])?;
    let pv = lab.document(&[
        "get",
        "pv",
        string(&pvc["spec"], "volumeName")?,
        "-o",
        "json",
    ])?;
    storage_identity(pod, &pvc, &pv)
}

/// Bind the data mount to the same Kubernetes storage objects across replacement.
/// Admission-generated token volumes are unrelated to persistent backend data.
fn storage_identity(pod: &Value, pvc: &Value, pv: &Value) -> Result<Value> {
    let containers = pod["spec"]["containers"]
        .as_array()
        .context("Backend containers")?;
    let containers: Vec<_> = containers
        .iter()
        .filter(|c| c["name"] == "object-store")
        .collect();
    ensure!(containers.len() == 1, "Expected one backend container");
    let mounts = containers[0]["volumeMounts"]
        .as_array()
        .context("Backend mounts")?;
    let mounts: Vec<_> = mounts
        .iter()
        .filter(|m| m["mountPath"] == "/data")
        .collect();
    ensure!(mounts.len() == 1, "Expected one /data mount");
    let mount = mounts[0];
    let volume_name = string(mount, "name")?;
    let volumes = pod["spec"]["volumes"]
        .as_array()
        .context("Backend volumes")?;
    let volumes: Vec<_> = volumes
        .iter()
        .filter(|v| v["name"] == volume_name)
        .collect();
    ensure!(volumes.len() == 1, "Expected one data volume");
    let volume = volumes[0];
    ensure!(
        volume["persistentVolumeClaim"]["claimName"] == "data-object-store-0",
        "Unexpected backend PVC"
    );
    ensure!(
        pvc["metadata"]["name"] == "data-object-store-0"
            && pvc["metadata"]["namespace"] == "slatedb-lab",
        "Unexpected PVC identity"
    );
    let pvc_uid = string(&pvc["metadata"], "uid")?;
    let pv_name = string(&pvc["spec"], "volumeName")?;
    let pv_uid = string(&pv["metadata"], "uid")?;
    ensure!(
        !pvc_uid.is_empty() && !pv_name.is_empty() && !pv_uid.is_empty(),
        "Empty persistent storage identity"
    );
    ensure!(
        pv["metadata"]["name"] == pv_name
            && pv["spec"]["claimRef"]["uid"] == pvc_uid
            && pv["spec"]["claimRef"]["name"] == "data-object-store-0"
            && pv["spec"]["claimRef"]["namespace"] == "slatedb-lab",
        "PV binding differs from backend PVC"
    );
    Ok(
        json!({"data_mount":mount,"data_volume":volume,"pvc_name":"data-object-store-0","pvc_namespace":"slatedb-lab","pvc_uid":pvc_uid,"pv_name":pv_name,"pv_uid":pv_uid}),
    )
}

pub fn setting(name: &str, default: u64, low: u64, high: u64) -> Result<u64> {
    let value = std::env::var(name)
        .unwrap_or_else(|_| default.to_string())
        .parse()?;
    ensure!(
        (low..=high).contains(&value),
        "{name} outside supported bounds"
    );
    Ok(value)
}

/// Restore only the immutable, receipted fault target, even after controller interruption.
pub fn restore_fault(lab: &Lab, case: &Path, identity: &Value) -> Result<()> {
    let id = string(identity, "Id")?;
    ensure!(
        load(&case.join("fault-intent.json"))?["node"] == *identity,
        "Fault identity differs from durable intent"
    );
    let mut cleanup = lab.native.clone();
    cleanup.interrupted = Arc::new(AtomicBool::new(false));
    let current: Value = serde_json::from_str(&cleanup.run(&["docker", "inspect", id], "", 15)?)?;
    ensure!(
        current[0]["Id"] == *identity.get("Id").unwrap()
            && current[0]["Config"]["Labels"] == identity["Config"]["Labels"],
        "Owned fault target identity changed"
    );
    if current[0]["State"]["Paused"] == true {
        cleanup.run(&["docker", "unpause", id], "", 15)?;
    }
    let after: Value = serde_json::from_str(&cleanup.run(&["docker", "inspect", id], "", 15)?)?;
    ensure!(
        after[0]["Id"] == identity["Id"] && after[0]["State"]["Paused"] == false,
        "Owned fault target remains paused"
    );
    save(
        &case.join("fault-restored.json"),
        &json!({"container_id":id,"paused":false}),
    )
}

#[cfg(test)]
mod storage_tests {
    use super::*;
    fn fixture() -> (Value, Value, Value) {
        (
            json!({"spec":{"containers":[{"name":"object-store","volumeMounts":[{"name":"data","mountPath":"/data"}]}],"volumes":[{"name":"data","persistentVolumeClaim":{"claimName":"data-object-store-0"}},{"name":"kube-api-access-before","projected":{"sources":[]}}]}}),
            json!({"metadata":{"name":"data-object-store-0","namespace":"slatedb-lab","uid":"pvc-original"},"spec":{"volumeName":"pv-original"}}),
            json!({"metadata":{"name":"pv-original","uid":"pv-uid"},"spec":{"claimRef":{"name":"data-object-store-0","namespace":"slatedb-lab","uid":"pvc-original"}}}),
        )
    }
    #[test]
    fn projected_token_replacement_keeps_persistent_identity() -> Result<()> {
        let (mut pod, pvc, pv) = fixture();
        let before = storage_identity(&pod, &pvc, &pv)?;
        pod["spec"]["volumes"][1]["name"] = json!("kube-api-access-after");
        assert_eq!(before, storage_identity(&pod, &pvc, &pv)?);
        Ok(())
    }
    #[test]
    fn persistent_replacement_or_changed_data_mount_is_rejected() -> Result<()> {
        let (pod, pvc, pv) = fixture();
        let before = storage_identity(&pod, &pvc, &pv)?;
        let mut replacement = pvc.clone();
        replacement["metadata"]["uid"] = json!("pvc-replacement");
        assert!(storage_identity(&pod, &replacement, &pv).is_err());
        let mut rebound = pv.clone();
        rebound["spec"]["claimRef"]["uid"] = json!("pvc-replacement");
        assert_ne!(before, storage_identity(&pod, &replacement, &rebound)?);
        let mut replacement = pv.clone();
        replacement["metadata"]["uid"] = json!("pv-replacement");
        assert_ne!(before, storage_identity(&pod, &pvc, &replacement)?);
        let mut other_pvc = pvc.clone();
        let mut other_pv = pv.clone();
        other_pvc["spec"]["volumeName"] = json!("another-pv");
        other_pv["metadata"]["name"] = json!("another-pv");
        assert_ne!(before, storage_identity(&pod, &other_pvc, &other_pv)?);
        let mut remounted = pod.clone();
        remounted["spec"]["containers"][0]["volumeMounts"][0]["subPath"] = json!("other-data");
        assert_ne!(before, storage_identity(&remounted, &pvc, &pv)?);
        remounted["spec"]["containers"][0]["volumeMounts"][0]["mountPath"] = json!("/other");
        assert!(storage_identity(&remounted, &pvc, &pv).is_err());
        let mut changed = pod.clone();
        changed["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"] =
            json!("different-data");
        assert!(storage_identity(&changed, &pvc, &pv).is_err());
        Ok(())
    }
}
