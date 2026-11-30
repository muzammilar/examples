//! Validate the local Compose topology before accepting a fault or disk change.
use crate::{array, field, invalid, object};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

const DISKS: [&str; 4] = ["rustfs0", "rustfs1", "rustfs2", "rustfs3"];
const SERVICES: [&str; 5] = ["rustfs0", "rustfs1", "rustfs2", "rustfs3", "s3"];
const PROJECT_LABEL: &str = "com.docker.compose.project";
const SERVICE_LABEL: &str = "com.docker.compose.service";
const WORKDIR_LABEL: &str = "com.docker.compose.project.working_dir";
const VOLUME_LABEL: &str = "com.docker.compose.volume";

fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    field(value, key)?
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(format!("Expected nonempty topology field {key}")))
}

fn count(value: &Value, key: &str) -> io::Result<u64> {
    field(value, key)?
        .as_u64()
        .ok_or_else(|| invalid(format!("Expected nonnegative integer topology field {key}")))
}

fn flag(value: &Value, key: &str) -> io::Result<bool> {
    field(value, key)?
        .as_bool()
        .ok_or_else(|| invalid(format!("Expected Boolean topology field {key}")))
}

fn roster<'a>(value: &'a Value, roles: &[&str]) -> io::Result<&'a Map<String, Value>> {
    let values = object(value)?;
    if values.len() != roles.len() || roles.iter().any(|role| !values.contains_key(*role)) {
        return Err(invalid("Incomplete or foreign infrastructure roster"));
    }
    Ok(values)
}

fn disk_label(role: &str) -> io::Result<String> {
    let slot = DISKS
        .iter()
        .position(|name| *name == role)
        .ok_or_else(|| invalid("Unknown native disk slot"))?;
    Ok(format!("data{slot}0"))
}

fn mounts<'a>(container: &'a Value, key: &str, target: &str) -> io::Result<&'a Value> {
    let mut matches = array(field(container, "Mounts")?)?
        .iter()
        .filter(|mount| mount[key] == target);
    let mount = matches
        .next()
        .ok_or_else(|| invalid("Native drive requires a direct mount"))?;
    if matches.next().is_some() {
        return Err(invalid("Duplicate native drive mount destination"));
    }
    Ok(mount)
}

fn disk_name(container: &Value, role: &str, project: &str) -> io::Result<String> {
    let label = disk_label(role)?;
    let name = format!("{project}_{label}");
    if array(field(container, "Mounts")?)?.len() != 2 {
        return Err(invalid(format!(
            "Native drive requires exactly two direct mounts: {role}"
        )));
    }
    let parent = mounts(container, "Destination", "/data")?;
    let direct = mounts(container, "Destination", "/data/disk0")?;
    let configured = mounts(field(container, "HostConfig")?, "Target", "/data/disk0")?;
    if parent["Type"] != "volume"
        || parent["Name"] != name
        || direct["Type"] != "volume"
        || direct["Name"] != name
        || configured["Type"] != "volume"
        || configured["Source"] != name
        || configured["VolumeOptions"]["Subpath"] != "disk0"
    {
        return Err(invalid(format!(
            "Invalid direct mount for native disk {role}"
        )));
    }
    Ok(name)
}

fn labels(container: &Value) -> io::Result<&Value> {
    field(field(container, "Config")?, "Labels")
}

fn inventory(raw: &Value, project: &str, workdir: &str) -> io::Result<Value> {
    let mut result = Map::new();
    let mut seen = BTreeSet::new();
    for container in array(raw)? {
        let labels = labels(container)?;
        let service = text(labels, SERVICE_LABEL)?;
        if !SERVICES.contains(&service) {
            continue;
        }
        if text(labels, PROJECT_LABEL)? != project
            || text(labels, WORKDIR_LABEL)? != workdir
            || !seen.insert(text(container, "Id")?)
            || result.contains_key(service)
        {
            return Err(invalid(format!("Foreign or duplicate service: {service}")));
        }
        if service != "s3" {
            disk_name(container, service, project)?;
        } else if array(field(container, "Mounts")?)?
            .iter()
            .any(|mount| mount["Type"] == "volume")
        {
            return Err(invalid("Unexpected native volume on the S3 gateway"));
        }
        result.insert(service.to_owned(), container.clone());
    }
    let result = Value::Object(result);
    roster(&result, &SERVICES)?;
    Ok(result)
}

fn incarnation(value: &Value) -> io::Result<(&str, u64, &str, u64)> {
    let state = field(value, "State")?;
    Ok((
        text(value, "Id")?,
        count(value, "RestartCount")?,
        text(state, "StartedAt")?,
        count(state, "Pid")?,
    ))
}

fn survivors(before: &Value, after: &Value, target: &str) -> io::Result<()> {
    let before = roster(before, &SERVICES)?;
    let after = roster(after, &SERVICES)?;
    if !SERVICES.contains(&target) {
        return Err(invalid("Unknown fault target"));
    }
    for service in SERVICES.into_iter().filter(|name| *name != target) {
        let original = incarnation(&before[service])?;
        let observed = incarnation(&after[service])?;
        if original != observed
            || observed.3 == 0
            || !flag(field(&after[service], "State")?, "Running")?
        {
            return Err(invalid(format!("survivor restarted or stopped: {service}")));
        }
    }
    Ok(())
}

fn stopped(
    original: &Value,
    stopped: &Value,
    project: &str,
    target: &str,
    disk: bool,
) -> io::Result<Value> {
    let before = incarnation(original)?;
    let after = incarnation(stopped)?;
    let state = field(stopped, "State")?;
    let labels = labels(stopped)?;
    if !SERVICES.contains(&target)
        || text(labels, PROJECT_LABEL)? != project
        || text(labels, SERVICE_LABEL)? != target
        || (before.0, before.1, before.2) != (after.0, after.1, after.2)
        || before.3 == 0
        || !flag(field(original, "State")?, "Running")?
        || after.3 != 0
        || flag(state, "Running")?
        || flag(state, "OOMKilled")?
        || count(state, "ExitCode")? != 137
    {
        return Err(invalid("Exact fault target did not exit 137 with SIGKILL"));
    }
    if disk {
        disk_name(original, target, project)?;
        Ok(json!(disk_name(stopped, target, project)?))
    } else {
        Ok(Value::Null)
    }
}

fn owned_volume<'a>(raw: &'a Value, project: &str, label: &str) -> io::Result<&'a str> {
    let labels = field(raw, "Labels")?;
    if text(raw, "Name")? != format!("{project}_{label}")
        || text(raw, "Driver")? != "local"
        || text(raw, "Scope")? != "local"
        || text(labels, PROJECT_LABEL)? != project
        || text(labels, VOLUME_LABEL)? != label
    {
        return Err(invalid("Foreign or nonlocal native volume"));
    }
    text(raw, "CreatedAt")
}

fn volumes(raw: &Value, project: &str) -> io::Result<Value> {
    let mut out = BTreeMap::new();
    for value in array(raw)? {
        let label = text(field(value, "Labels")?, VOLUME_LABEL)?;
        if !["data00", "data10", "data20", "data30"].contains(&label)
            || out
                .insert(text(value, "Name")?, owned_volume(value, project, label)?)
                .is_some()
        {
            return Err(invalid("Foreign or duplicate native volume"));
        }
    }
    if out.len() != DISKS.len() {
        return Err(invalid("Incomplete native volume inventory"));
    }
    Ok(json!(out))
}

fn replaced_volume(
    before: &Value,
    after: &Value,
    removed: &Value,
    project: &str,
    target: &str,
) -> io::Result<()> {
    let label = disk_label(target)?;
    let original_birth = owned_volume(removed, project, &label)?;
    let name = format!("{project}_{label}");
    if object(before)?.len() != DISKS.len()
        || object(after)?.len() != DISKS.len()
        || text(before, &name)? != original_birth
    {
        return Err(invalid(
            "Removed volume receipt differs from original fixture",
        ));
    }
    for role in DISKS {
        let actual = format!("{project}_{}", disk_label(role)?);
        let changed = text(before, &actual)? != text(after, &actual)?;
        if changed != (target == role) {
            return Err(invalid(
                "Volume births do not prove only the declared replacement",
            ));
        }
    }
    Ok(())
}

fn disks(before: &Value, after: &Value, mode: &str, target: &str) -> io::Result<()> {
    if !SERVICES.contains(&target) || !matches!(mode, "process" | "disk") {
        return Err(invalid("Unknown native disk transition"));
    }
    if mode == "disk" {
        disk_label(target)?;
    }
    if text(before, "deployment")? != text(after, "deployment")? {
        return Err(invalid("Native deployment changed"));
    }
    roster(field(before, "disks")?, &DISKS)?;
    roster(field(after, "disks")?, &DISKS)?;
    for role in DISKS {
        if text(&before["disks"], role)? != text(&after["disks"], role)?
            && (mode != "disk" || target != role)
        {
            return Err(invalid(format!(
                "Unexpected native disk UUID transition: {role}"
            )));
        }
    }
    Ok(())
}

fn full_stop(before: &Value, offline: &Value) -> io::Result<()> {
    let before = roster(before, &SERVICES)?;
    let offline = roster(offline, &SERVICES)?;
    for role in SERVICES {
        let observed = &offline[role];
        if text(&before[role], "Id")? != text(observed, "Id")?
            || flag(field(observed, "State")?, "Running")?
            || incarnation(observed)?.3 != 0
        {
            return Err(invalid("Full shutdown did not stop every owned process"));
        }
    }
    Ok(())
}

fn reopen(before: &Value, after: &Value) -> io::Result<()> {
    let before = roster(before, &SERVICES)?;
    let after = roster(after, &SERVICES)?;
    for role in SERVICES {
        let old = incarnation(&before[role])?;
        let new = incarnation(&after[role])?;
        if old.0 != new.0
            || old.2 == new.2
            || new.3 == 0
            || !flag(field(&after[role], "State")?, "Running")?
        {
            return Err(invalid(format!(
                "Expected retained container with a restarted process: {role}"
            )));
        }
    }
    Ok(())
}

pub fn request(mode: &str, input: &Value) -> io::Result<Value> {
    let field = |key| field(input, key);
    let text = |key| text(input, key);
    match mode {
        "inventory" => return inventory(field("containers")?, text("project")?, text("workdir")?),
        "volumes" => return volumes(field("volumes")?, text("project")?),
        "survivors" => survivors(field("before")?, field("after")?, text("target")?)?,
        "stopped" => {
            return stopped(
                field("before")?,
                field("after")?,
                text("project")?,
                text("target")?,
                flag(input, "disk")?,
            );
        }
        "removed-volume" => {
            let birth = owned_volume(
                field("removed")?,
                text("project")?,
                &disk_label(text("target")?)?,
            )?;
            if birth != text("birth")? {
                return Err(invalid("Original volume birth changed before removal"));
            }
        }
        "replaced-volume" => replaced_volume(
            field("before")?,
            field("after")?,
            field("removed")?,
            text("project")?,
            text("target")?,
        )?,
        "disks" => disks(
            field("before")?,
            field("after")?,
            text("mode")?,
            text("target")?,
        )?,
        "full-stop" => full_stop(field("before")?, field("offline")?)?,
        "reopen" => reopen(field("before")?, field("after")?)?,
        _ => return Err(invalid("Unknown RustFS topology proof")),
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests;
