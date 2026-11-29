use crate::{
    Result, deployment::Lab, history, lifecycle::setting, resources::Recorder, state, topology,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
fn phase(lab: &Lab, value: &str) -> Result<()> {
    state::replace_file(&lab.results.join("native-phase"), value.as_bytes())
}
fn wait_file(lab: &Lab, path: &Path, task: &Path) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        lab.runner.check()?;
        if path.exists() {
            state::regular(path)?;
            let ready: Value = state::read_json(path)?;
            if ready != true {
                return Err("Malformed actor readiness receipt".into());
            }
            return Ok(());
        }
        let t: Value = state::read_json(task)?;
        let v = lab.inspect("container", t["id"].as_str().ok_or("actor ID")?)?;
        if v["State"]["Running"] != true {
            return Err(
                "Actor exited before durable readiness; preserve its task and witness".into(),
            );
        }
        if Instant::now() >= until {
            return Err("Actor readiness deadline".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn marker(path: &Path) -> Result<()> {
    state::write_once(path, b"")
}
pub fn scenario(lab: &Lab, kind: &str, objects: u64) -> Result<()> {
    lab.ready()?;
    let payload = setting("PAYLOAD_BYTES", 262144, 64, 4 * 1024 * 1024)?;
    let free = lab
        .compose(&["exec", "-T", "dn1", "df", "-Pk", "/data"], 30)?
        .lines()
        .nth(1)
        .ok_or("df row")?
        .split_whitespace()
        .nth(3)
        .ok_or("df available")?
        .parse::<u64>()?
        * 1024;
    let required = 4 * 1024u64.pow(3) + objects * payload * 6 + 30 * 1024u64.pow(2) * 6;
    if free < required {
        return Err("Insufficient bounded test disk reserve; no input started".into());
    }
    let protected = if kind == "datanode-loss" {
        Some(topology::protected(lab)?)
    } else {
        None
    };
    let run = lab.workload(&["init", &objects.to_string(), &payload.to_string()])?;
    history::valid_run(&run)?;
    history::register(lab, &run, kind)?;
    let dir = lab.results.join("native-state/cases").join(&run);
    let recorder = Recorder::start(lab, kind)?;
    let mut actors = Vec::<PathBuf>::new();
    let mut stopped: Option<Value> = None;
    let result = (|| -> Result<()> {
        phase(lab, &format!("{kind}:publish"))?;
        let name = format!("{}-{run}-writer", lab.project);
        let interval = if kind == "healthy" { "5" } else { "250" };
        let writer = lab.launch(&name, "writer", &["writer", &run, interval])?;
        actors.push(writer.clone());
        wait_file(lab, &dir.join("writer-ready.json"), &writer)?;
        let reader = lab.launch(
            &format!("{}-{run}-reader", lab.project),
            "live-reader",
            &["watch", &run],
        )?;
        actors.push(reader.clone());
        wait_file(lab, &dir.join("reader-ready.json"), &reader)?;
        let mut fault = json!({});
        let mut restart_ns = 0;
        if kind != "healthy" {
            let (role, target) = if kind == "om-failover" {
                let initial = topology::wait_om(lab, &dir, None)?;
                let role = initial["leader"].as_str().ok_or("OM leader")?.to_owned();
                fault["initial_om"] = initial;
                (role, None)
            } else {
                let (id, before) = protected.as_ref().ok_or("protected container")?;
                let (role, target, v) = topology::choose_dn(lab, &run, *id, before)?;
                fault = v;
                (role, Some(target))
            };
            let owner = lab.owner(false)?;
            let cid = owner["inventory"]["containers"][&role]["Id"]
                .as_str()
                .ok_or("owned fault member")?
                .to_owned();
            fault["role"] = role.clone().into();
            fault["injection_requested_at_ns"] = serde_json::to_value(state::now()?)?;
            let intent = seal_fault(
                lab,
                &dir,
                &owner["inventory"]["containers"][&role],
                &role,
                kind,
            )?;
            // Even a timeout or interruption can follow an effective daemon kill.
            // Establish restoration ownership BEFORE sending that request.
            stopped = Some(intent);
            crate::process::success(lab.docker(&["kill", &cid], 30)?, "crash owned native role")?;
            let v = lab.inspect("container", &cid)?;
            if v["State"]["Running"] != false
                || v["State"]["OOMKilled"] != false
                || v["State"]["ExitCode"] != 137
            {
                return Err("Native SIGKILL fault did not occur".into());
            }
            fault["injected_at_ns"] = serde_json::to_value(state::now()?)?;
            fault["state"] = v["State"].clone();
            state::write_json_once(&dir.join("fault.json"), &fault)?;
            let fault_start = Instant::now();
            phase(lab, &format!("{kind}:outage"))?;
            marker(&dir.join("release-writer"))?;
            if kind == "om-failover" {
                let p = topology::wait_om(lab, &dir, Some(&role))?;
                state::write_json_once(&dir.join("replacement-om.json"), &p)?;
            } else {
                let (id, before) = protected.as_ref().ok_or("protected")?;
                let p = topology::wait_closed(lab, &dir, *id, target.as_deref())?;
                let ids = p["healthy_closed_ids"].as_array().ok_or("copies")?;
                if !ids.iter().any(|x| {
                    !before["healthy_closed_ids"]
                        .as_array()
                        .is_some_and(|a| a.contains(x))
                }) {
                    return Err("No new replica on surviving spare capacity".into());
                }
                if p["sequences"] != before["sequences"]
                    || p["bytes_per_copy"] != before["bytes_per_copy"]
                    || p["blocks_per_copy"] != before["blocks_per_copy"]
                {
                    return Err("Protected closed-container contents changed during repair".into());
                }
                state::write_json_once(&dir.join("repaired-while-target-down.json"), &p)?;
            }
            while fault_start.elapsed() < Duration::from_secs(45) {
                lab.runner.check()?;
                std::thread::sleep(Duration::from_millis(100));
            }
            if lab.inspect("container", &cid)?["State"]["Running"] != false {
                return Err("Fault target returned before outage validation".into());
            }
            let control = fs::read_to_string(lab.results.join("native-control-case"))?;
            lab.workload(&["verify", control.trim()])?;
            state::write_json_once(
                &dir.join("control-verified-during-outage.json"),
                &json!({"passed":true,"at_ns":state::now()?}),
            )?;
            phase(lab, &format!("{kind}:rejoin"))?;
            restart_ns = state::now()?;
            restore_fault(
                lab,
                &dir,
                stopped.as_ref().ok_or("Missing fault restoration intent")?,
            )?;
            let state = lab.inspect("container", &cid)?;
            state::write_json_once(
                &dir.join("restarted-member.json"),
                &json!({"requested_at_ns":restart_ns,"observed_at_ns":state::now()?,"state":state["State"]}),
            )?;
            stopped = None;
            let recovered = if kind == "om-failover" {
                topology::wait_om(lab, &dir, None)?
            } else {
                topology::wait_closed(lab, &dir, protected.as_ref().ok_or("protected")?.0, None)?
            };
            state::write_json_once(&dir.join("recovered-membership.json"), &recovered)?;
            let t: Value = state::read_json(&writer)?;
            if lab.inspect("container", t["id"].as_str().ok_or("writer ID")?)?["State"]["Running"]
                != true
            {
                return Err("Writer exhausted before recovery; preserve bounded trial".into());
            }
            marker(&dir.join("stop-writer"))?;
        } else {
            marker(&dir.join("release-writer"))?;
        }
        lab.finish(&writer, 240)?;
        actors.retain(|x| x != &writer);
        let done: Value = state::read_json(&dir.join("writer-done.json"))?;
        if kind == "healthy" {
            if done["ambiguous"] != 0 || done["acknowledged"] != objects {
                return Err("Healthy publication incomplete".into());
            }
            lab.workload(&["multipart", &run])?;
        } else {
            let attempts = done["attempted"].as_u64().ok_or("attempts")?;
            let ack = done["acknowledged"].as_u64().ok_or("ACKs")?;
            if attempts == 0 || ack as f64 / (attempts as f64) < 0.95 {
                return Err("Fault ACK rate below declared .95".into());
            }
            let start = fault["injected_at_ns"].as_u64().ok_or("fault time")? as u128;
            let records = history::rows(&dir.join("writer.jsonl"), false)?;
            let during = records
                .iter()
                .filter(|v| {
                    v["outcome"] == "ack"
                        && v["at_ns"]
                            .as_u64()
                            .is_some_and(|t| (t as u128) >= start && (t as u128) < restart_ns)
                })
                .count();
            if during == 0 {
                return Err("No acknowledged progress while target was proven down".into());
            }
            state::write_json_once(
                &dir.join("source-progress.json"),
                &json!({"acknowledged_during_outage":during,"attempted":attempts,"acknowledged":ack,"ambiguous":done["ambiguous"]}),
            )?;
        }
        phase(lab, &format!("{kind}:verify"))?;
        lab.workload(&["verify", &run])?;
        marker(&dir.join("stop-reader"))?;
        lab.finish(&reader, 90)?;
        actors.retain(|x| x != &reader);
        history::inventory(&dir)?;
        state::write_json_once(
            &dir.join("case-status.json"),
            &json!({"passed":true,"kind":kind,"objects":objects,"acknowledged":done["acknowledged"],"ambiguous":done["ambiguous"]}),
        )?;
        history::seal_case(&dir)?;
        if kind == "healthy" {
            state::write_once(&lab.results.join("native-control-case"), run.as_bytes())?;
        }
        Ok(())
    })();
    let restoration = if let Some(intent) = stopped {
        restore_fault(lab, &dir, &intent)
    } else {
        Ok(())
    };
    // Cooperative markers preserve caller outcomes. Never invent completion/removal
    // for a timed-out daemon task; its receipt remains unresolved and blocks reuse.
    for name in ["release-writer", "stop-writer", "stop-reader"] {
        let _ = marker(&dir.join(name));
    }
    if let Err(ref e) = result {
        let _ = state::write_json_once(
            &dir.join("case-status.json"),
            &json!({"passed":false,"kind":kind,"error":e.to_string(),"unresolved_tasks":actors}),
        );
    }
    let collected = recorder.finish();
    state::write_json_once(
        &dir.join("controller-outcome.json"),
        &json!({"action_passed":result.is_ok()&&collected.is_ok()&&restoration.is_ok(),"fault_restoration_error":restoration.as_ref().err().map(|e|e.to_string()),"case_error":result.as_ref().err().map(|e|e.to_string()),"resource_capture_error":collected.as_ref().err().map(|e|e.to_string())}),
    )?;
    result?;
    restoration?;
    collected
}
pub fn rolling(lab: &Lab) -> Result<()> {
    history::verify_all(lab)?;
    let control = fs::read_to_string(lab.results.join("native-control-case"))?;
    let dir = lab.results.join("native-state/cases").join(control.trim());
    let initial = topology::wait_om(lab, &dir, None)?;
    let leader = initial["leader"].as_str().ok_or("leader")?;
    let mut order = vec!["om1", "om2", "om3"];
    order.sort_by_key(|r| *r == leader);
    let recorder = Recorder::start(lab, "rolling-restart")?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let worker_lab = lab.clone();
    let worker_control = control.clone();
    let worker = std::thread::spawn(move || -> Result<Vec<Value>> {
        let mut probes = Vec::new();
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            let start = state::now()?;
            let outcome = worker_lab.workload(&["verify", worker_control.trim()]);
            probes.push(json!({"started_at_ns":start,"ended_at_ns":state::now()?,"passed":outcome.is_ok(),"error":outcome.err().map(|e|e.to_string())}));
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(probes)
    });
    let mut events = Vec::new();
    let result = (|| -> Result<()> {
        for role in order {
            let owner = lab.owner(false)?;
            let id = owner["inventory"]["containers"][role]["Id"]
                .as_str()
                .ok_or("OM ID")?;
            let before = lab.inspect("container", id)?;
            crate::process::success(
                lab.docker(&["restart", "--time", "20", id], 90)?,
                "retained metadata restart",
            )?;
            let members = topology::wait_om(lab, &dir, None)?;
            events.push(json!({"role":role,"container_id":id,"previous_started_at":before["State"]["StartedAt"],"new_started_at":lab.inspect("container",id)?["State"]["StartedAt"],"membership":members}));
        }
        Ok(())
    })();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let probes = worker.join().map_err(|_| "Reader thread panicked")??;
    state::write_json_once(
        &lab.results.join(format!(
            "native-metadata-rolling-restart-{}.json",
            state::now()?
        )),
        &json!({"events":events,"read_probes":probes,"scope":"Retained-state restart with live full-control readers; no live-writer claim"}),
    )?;
    recorder.finish()?;
    result?;
    if probes.is_empty() || probes.iter().any(|p| p["passed"] != true) {
        return Err(
            "Strict rolling read availability failed; later data recovery does not erase it".into(),
        );
    }
    Ok(())
}

/// Restoration is identity-bound and independently bounded; an interrupted
/// experiment stays failed even when this cleanup successfully restarts its node.
fn restore_fault(lab: &Lab, dir: &Path, intent: &Value) -> Result<()> {
    if intent["checkout_root"] != lab.root.to_str().ok_or("root")?
        || intent["docker_endpoint"] != lab.endpoint
    {
        return Err("Fault restoration belongs to another checkout or local endpoint".into());
    }
    let target = &intent["target"];
    if target["Labels"]["com.docker.compose.project"] != lab.project
        || target["Labels"]["com.docker.compose.service"] != intent["role"]
    {
        return Err("Fault restoration target is not an owned service in this example".into());
    }
    let id = target["Id"].as_str().ok_or("Immutable fault target ID")?;
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Fault target must be a full immutable container ID".into());
    }
    let inspect = || -> Result<Value> {
        let text = crate::process::success(
            lab.recovery_docker(&["container", "inspect", id], 15)?,
            "inspect fault target for restoration",
        )?;
        let values: Vec<Value> = serde_json::from_str(&text)?;
        if values.len() != 1 {
            return Err("Expected exactly one fault restoration target".into());
        }
        let value = values[0].clone();
        if crate::ownership::container_identity(&value)?
            != crate::ownership::normalize_container_identity(target)?
        {
            return Err("Fault target was replaced or reconfigured; refuse restoration".into());
        }
        Ok(value)
    };
    let before = inspect()?;
    let result = (|| -> Result<Value> {
        if before["State"]["Running"] == false {
            crate::process::success(
                lab.recovery_docker(&["container", "start", id], 30)?,
                "restore exact owned fault target",
            )?;
        }
        let after = inspect()?;
        if after["State"]["Running"] != true {
            return Err("Fault target did not resume after bounded restoration".into());
        }
        Ok(after)
    })();
    state::write_json_once(
        &dir.join(format!("fault-restoration-{}.json", state::now()?)),
        &json!({"intent":intent,"before":before["State"],"passed":result.is_ok(),"after":result.as_ref().ok().map(|v|v["State"].clone()),"error":result.as_ref().err().map(|e|e.to_string()),"scope":"Bounded immutable-ID restoration only; never converts failed or ambiguous fault injection into a pass"}),
    )?;
    result.map(|_| ())
}

fn seal_fault(lab: &Lab, dir: &Path, target: &Value, role: &str, kind: &str) -> Result<Value> {
    let intent = json!({"target":target,"role":role,"checkout_root":lab.root,"docker_endpoint":lab.endpoint,"requested_at_ns":state::now()?,"kind":kind});
    state::write_json_once(&dir.join("fault-intent.json"), &intent)?;
    Ok(intent)
}
#[cfg(test)]
mod fault_tests {
    use super::*;
    #[test]
    fn ambiguous_kill_and_interruption_still_restore_exact_target() -> Result<()> {
        let root = state::test_directory("ambiguous-kill")?;
        let id = "a".repeat(64);
        let script = format!(
            "#!/bin/sh\nprintf '%s\n' \"$*\" >> calls\ncase \"$1 $2\" in\n 'kill {id}') test -f case/fault-intent.json || exit 99; touch stopped; exit 70 ;;\n 'container inspect') if test -f restored; then cat after.json; else cat before.json; fi ;;\n 'container start') test \"$3\" = '{id}' || exit 98; touch restored; echo '{id}' ;;\n *) exit 97 ;;\nesac\n"
        );
        let lab = Lab::fixture(root.clone(), &script)?;
        let case = root.join("case");
        fs::create_dir(&case)?;
        let before = json!({"Id":id,"Name":"/fixture-dn1","Image":"sha256:sealed","Config":{"Labels":{"com.docker.compose.project":"fixture","com.docker.compose.service":"dn1"}},"Mounts":[],"NetworkSettings":{"Networks":{}},"State":{"Running":false}});
        let mut after = before.clone();
        after["State"]["Running"] = true.into();
        fs::write(
            root.join("before.json"),
            serde_json::to_vec(&json!([before]))?,
        )?;
        fs::write(
            root.join("after.json"),
            serde_json::to_vec(&json!([after]))?,
        )?;
        let target = crate::ownership::container_identity(&before)?;
        let intent = seal_fault(&lab, &case, &target, "dn1", "datanode-loss")?;
        let killed = crate::process::success(
            lab.docker(&["kill", &id], 2)?,
            "injected ambiguous CLI error",
        );
        assert!(killed.is_err());
        assert!(root.join("stopped").exists());
        lab.runner.request_termination();
        assert!(lab.runner.check().is_err());
        restore_fault(&lab, &case, &intent)?;
        assert!(root.join("restored").exists());
        assert!(killed.is_err());
        let calls = fs::read_to_string(root.join("calls"))?;
        assert!(calls.lines().any(|x| x == format!("container start {id}")));
        assert!(!calls.contains("compose"));
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn restoration_refuses_endpoint_switch_without_native_calls() -> Result<()> {
        let root = state::test_directory("restore-endpoint")?;
        let lab = Lab::fixture(root.clone(), "#!/bin/sh\ntouch called\nexit 99\n")?;
        let intent = json!({"checkout_root":root,"docker_endpoint":"unix:///other"});
        assert!(restore_fault(&lab, &root, &intent).is_err());
        assert!(!root.join("called").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
