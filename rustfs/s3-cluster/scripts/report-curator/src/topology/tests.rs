use super::*;

const PROJECT: &str = "rustfs-s3-cluster";
const WORKDIR: &str = "/repo/rustfs/s3-cluster";

fn container(role: &str) -> Value {
    let mut result = json!({
        "Id": role, "RestartCount": 0,
        "Config": {"Labels": {PROJECT_LABEL: PROJECT, SERVICE_LABEL: role, WORKDIR_LABEL: WORKDIR}},
        "State": {"Running": true, "OOMKilled": false, "ExitCode": 0, "Pid": 111, "StartedAt": "original"},
        "Mounts": [],
    });
    if role != "s3" {
        let name = format!("{PROJECT}_{}", disk_label(role).unwrap());
        result["Mounts"] = json!([
            {"Type": "volume", "Name": name, "Destination": "/data"},
            {"Type": "volume", "Name": name, "Destination": "/data/disk0"},
        ]);
        result["HostConfig"] = json!({"Mounts": [{
            "Type": "volume", "Source": name, "Target": "/data/disk0",
            "VolumeOptions": {"Subpath": "disk0"},
        }]});
    }
    result
}

fn raw_inventory() -> Value {
    json!(SERVICES.map(container))
}

fn receipt(role: &str, birth: &str) -> Value {
    let label = disk_label(role).unwrap();
    json!({
        "Name": format!("{PROJECT}_{label}"),
        "Driver": "local", "Scope": "local", "CreatedAt": birth,
        "Labels": {PROJECT_LABEL: PROJECT, VOLUME_LABEL: label},
    })
}

#[test]
fn inventory_rejects_wrong_workdir_duplicate_slots_and_fake_direct_mounts() -> io::Result<()> {
    let captures = raw_inventory();
    assert_eq!(
        inventory(&captures, PROJECT, WORKDIR)?["rustfs0"],
        captures[0]
    );
    let mut foreign = captures.clone();
    foreign[0]["Config"]["Labels"][WORKDIR_LABEL] = json!("/another/repo");
    assert!(inventory(&foreign, PROJECT, WORKDIR).is_err());
    let mut aliases = captures.clone();
    aliases[1]["Id"] = captures[0]["Id"].clone();
    assert!(inventory(&aliases, PROJECT, WORKDIR).is_err());
    let mut wrong = captures.clone();
    wrong[0]["HostConfig"]["Mounts"][0]["VolumeOptions"]["Subpath"] = json!("another");
    assert!(inventory(&wrong, PROJECT, WORKDIR).is_err());
    let mut shadow = captures.clone();
    let direct = shadow[0]["Mounts"][1].clone();
    shadow[0]["Mounts"].as_array_mut().unwrap().push(direct);
    assert!(inventory(&shadow, PROJECT, WORKDIR).is_err());
    Ok(())
}

#[test]
fn fault_proof_requires_original_running_incarnation_and_non_oom_exit() -> io::Result<()> {
    let before = container("rustfs0");
    let mut dead = before.clone();
    dead["State"] = json!({
        "Running": false, "OOMKilled": false, "ExitCode": 137, "Pid": 0, "StartedAt": "original",
    });
    assert_eq!(
        stopped(&before, &dead, PROJECT, "rustfs0", true)?,
        format!("{PROJECT}_data00")
    );
    let mut oom = dead.clone();
    oom["State"]["OOMKilled"] = json!(true);
    assert!(stopped(&before, &oom, PROJECT, "rustfs0", true).is_err());
    let mut restarted = dead.clone();
    restarted["RestartCount"] = json!(1);
    assert!(stopped(&before, &restarted, PROJECT, "rustfs0", true).is_err());
    let mut foreign = dead;
    foreign["Config"]["Labels"][PROJECT_LABEL] = json!("foreign");
    assert!(stopped(&before, &foreign, PROJECT, "rustfs0", true).is_err());
    Ok(())
}

#[test]
fn replacement_requires_complete_owned_volume_birth_map_and_one_exact_slot() -> io::Result<()> {
    let raw = json!(DISKS.map(|role| receipt(role, "original")));
    let before = volumes(&raw, PROJECT)?;
    let mut after = before.clone();
    after[format!("{PROJECT}_data00")] = json!("replacement");
    let removed = &raw[0];
    replaced_volume(&before, &after, removed, PROJECT, "rustfs0")?;
    assert!(replaced_volume(&before, &before, removed, PROJECT, "rustfs0").is_err());
    assert!(replaced_volume(&before, &after, &raw[1], PROJECT, "rustfs0").is_err());
    let mut wrong_receipt = raw.clone();
    wrong_receipt[0]["CreatedAt"] = json!("other");
    assert!(replaced_volume(&before, &after, &wrong_receipt[0], PROJECT, "rustfs0").is_err());
    after[format!("{PROJECT}_data10")] = json!("unexpected");
    assert!(replaced_volume(&before, &after, removed, PROJECT, "rustfs0").is_err());
    let mut foreign = raw.clone();
    foreign[0]["Driver"] = json!("network");
    assert!(volumes(&foreign, PROJECT).is_err());
    let mut short = raw;
    short.as_array_mut().unwrap().pop();
    assert!(volumes(&short, PROJECT).is_err());
    Ok(())
}

#[test]
fn cold_reopen_keeps_all_original_ids_and_observes_every_process() -> io::Result<()> {
    let before = inventory(&raw_inventory(), PROJECT, WORKDIR)?;
    let mut offline = before.clone();
    let mut renewed = before.clone();
    for role in SERVICES {
        offline[role]["State"]["Running"] = json!(false);
        offline[role]["State"]["Pid"] = json!(0);
        renewed[role]["State"]["StartedAt"] = json!("new");
    }
    full_stop(&before, &offline)?;
    reopen(&before, &renewed)?;
    offline["s3"]["State"]["Pid"] = json!(1);
    assert!(full_stop(&before, &offline).is_err());
    renewed["s3"]["Id"] = json!("replacement");
    assert!(reopen(&before, &renewed).is_err());
    Ok(())
}
