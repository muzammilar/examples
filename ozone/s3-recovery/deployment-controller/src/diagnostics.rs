//! Explicit retained-volume correction paths. They neither retry mutations nor
//! turn the original failed sizing attempt into a passing workload.
use crate::{
    Result,
    deployment::{Lab, ROLES},
    history,
    ownership::capture_inventory,
    source::inputs,
    state,
    tasks::task_files,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
pub fn finish_tasks(lab: &Lab) -> Result<()> {
    let mut errors = Vec::new();
    for path in task_files(&lab.results)? {
        let task: Value = state::read_json(&path)?;
        if task["state"] == "complete" {
            continue;
        }
        if task["state"] == "launching" {
            errors.push(format!(
                "{} has no sealed immutable ID: inspect it manually; do not adopt by name",
                path.display()
            ));
            continue;
        }
        if let Err(e) = lab.finish(&path, 0) {
            errors.push(e.to_string());
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n").into());
    }
    Ok(())
}
pub(crate) fn reconcile_no_ack(lab: &Lab, run: &str) -> Result<()> {
    let dir = lab.results.join("native-state/cases").join(run);
    let (ack, attempts) = history::inventory(&dir)?;
    if !ack.is_empty() {
        return Err("Pre-input correction requires zero ACKs in every original case".into());
    }
    let prefix = format!("cases/{run}/");
    let visible: Value = serde_json::from_str(&lab.admin(&[
        "sh",
        "key",
        "list",
        "--length",
        "10000",
        "--prefix",
        &prefix,
        "/s3v/ozone-lab",
    ])?)?;
    let mut found = Vec::new();
    for item in visible.as_array().ok_or("Native key inventory")? {
        let key = item["name"].as_str().ok_or("key name")?;
        let expected = attempts
            .get(key)
            .ok_or("Unexpected key in failed original namespace")?;
        let text=lab.tool("admin",&["sh","-ec","AWS_ACCESS_KEY_ID=hadoop AWS_SECRET_ACCESS_KEY=local-ozone-secret-only AWS_DEFAULT_REGION=local AWS_MAX_ATTEMPTS=1 AWS_EC2_METADATA_DISABLED=true AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null aws --endpoint-url http://object-store:8333 --cli-connect-timeout 5 --cli-read-timeout 10 s3api get-object --bucket ozone-lab --key \"$1\" /tmp/diagnostic-body --query ContentLength --output text; sha256sum /tmp/diagnostic-body","sh",key],30)?;
        let mut lines = text.lines();
        let size = lines
            .next()
            .ok_or("Independent read size")?
            .parse::<u64>()?;
        let sha = lines
            .next()
            .and_then(|l| l.split_whitespace().next())
            .ok_or("Independent read SHA")?;
        if expected["bytes"] != size || expected["sha256"] != sha {
            return Err("Published ambiguous body differs from durable original witness".into());
        }
        found.push(json!({"key":key,"bytes":size,"sha256":sha}));
    }
    state::write_json_once(
        &dir.join(format!("reconciled-no-ack-{}.json", state::now()?)),
        &json!({"original_case_passed":false,"acknowledged":0,"published_ambiguous":found,"scope":"Independent local S3 read of original failed attempt; not workload qualification"}),
    )
}
pub fn correction(lab: &Lab, all_roles: bool) -> Result<()> {
    lab.pending()?;
    let mut owner = lab.owner(false)?;
    for (run, _) in history::cases(&lab.results)? {
        reconcile_no_ack(lab, &run)?;
    }
    let desired = inputs(&lab.root)?;
    let intent = lab.results.join("configuration-intent.json");
    if intent.exists() {
        return Err("Interrupted configuration correction: inspect original/new IDs and source before manual reconciliation".into());
    }
    state::write_json_once(
        &intent,
        &json!({"checkout_root":lab.root,"docker_endpoint":lab.endpoint,"original_owner":owner,"desired_inputs":desired,"all_roles":all_roles}),
    )?;
    let selected: Vec<_> = if all_roles {
        ROLES[1..].to_vec()
    } else {
        vec!["dn1", "dn2", "dn3", "dn4"]
    };
    for role in selected {
        let previous = owner["inventory"]["containers"][role].clone();
        lab.compose(&["up", "--detach", "--no-deps", role], 120)?;
        let observed = capture_inventory(lab)?;
        if observed["volumes"] != owner["inventory"]["volumes"]
            || observed["networks"] != owner["inventory"]["networks"]
        {
            return Err("Configuration correction changed persistent volume/network identity; preserved intent and data".into());
        }
        for other in ROLES {
            if other != role
                && observed["containers"][other] != owner["inventory"]["containers"][other]
            {
                return Err("Unexpected collateral member replacement".into());
            }
        }
        owner["inventory"] = observed;
        state::replace_file(
            &lab.results.join("native-ownership.json"),
            &serde_json::to_vec_pretty(&owner)?,
        )?;
        if role.starts_with("dn") {
            let cid = owner["inventory"]["containers"][role]["Id"]
                .as_str()
                .ok_or("replacement DN ID")?;
            let ip = lab.inspect("container", cid)?["NetworkSettings"]["Networks"]
                [format!("{}_lab", lab.project)]["IPAddress"]
                .as_str()
                .ok_or("DN IP")?
                .to_owned();
            let until = Instant::now() + Duration::from_secs(120);
            loop {
                lab.runner.check()?;
                let nodes: Value =
                    serde_json::from_str(&lab.admin(&["admin", "datanode", "list", "--json"])?)?;
                if nodes
                    .as_array()
                    .ok_or("DN list")?
                    .iter()
                    .any(|n| n["ipAddress"] == ip && n["healthState"] == "HEALTHY")
                {
                    break;
                }
                if Instant::now() >= until {
                    return Err("Corrected DN did not rejoin".into());
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        for (run, _) in history::cases(&lab.results)? {
            reconcile_no_ack(lab, &run)?;
        }
        state::write_json_once(
            &lab.results.join(format!(
                "native-configuration-correction-{role}-{}.json",
                state::now()?
            )),
            &json!({"previous":previous,"current":owner["inventory"]["containers"][role],"volumes":owner["inventory"]["volumes"],"original_failed_cases_remain_failed":true}),
        )?;
    }
    owner["inputs"] = desired;
    state::replace_file(
        &lab.results.join("native-ownership.json"),
        &serde_json::to_vec_pretty(&owner)?,
    )?;
    state::write_json_once(
        &lab.results.join(format!(
            "native-configuration-completed-{}.json",
            state::now()?
        )),
        &state::read_json::<Value>(&intent)?,
    )?;
    state::remove(&intent)?;
    Ok(())
}
