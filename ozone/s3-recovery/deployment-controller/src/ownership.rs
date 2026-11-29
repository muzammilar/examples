use crate::deployment::{IMAGE, Lab, ROLES};
use crate::source::inputs;
use crate::tasks::{task_files, validate_task};
use crate::{Result, state};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
impl Lab {
    pub(crate) fn pending(&self) -> Result<()> {
        for name in [
            "bootstrap-intent.json",
            "teardown-intent.json",
            "configuration-intent.json",
        ] {
            if self.results.join(name).exists() {
                return Err(format!(
                    "Pending {name}; inspect/reconcile the recorded lifecycle before new work"
                )
                .into());
            }
        }
        for entry in task_files(&self.results)? {
            let task: Value = state::read_json(&entry)?;
            if task["state"] != "complete" {
                return Err(format!("Unresolved daemon task {}; inspect it and its preserved journals; no automatic replay",entry.display()).into());
            }
        }
        Ok(())
    }
    pub fn owner(&self, allow_missing: bool) -> Result<Value> {
        let _task_guard = self
            .task_lock
            .lock()
            .map_err(|_| "Task ownership lock poisoned")?;
        let p = self.results.join("native-ownership.json");
        state::regular(&p)?;
        let owner: Value = state::read_json(&p)?;
        if owner["docker_endpoint"] != self.endpoint
            || owner["project"] != self.project
            || owner["root"] != self.root.to_str().ok_or("root")?
        {
            return Err("Ownership belongs to another checkout".into());
        }
        let mut inventory = owner["inventory"].clone();
        for path in task_files(&self.results)? {
            let task: Value = state::read_json(&path)?;
            if task["state"] == "running" || task["state"] == "removing" {
                let id = task["id"].as_str().ok_or("Task ID")?;
                let inspected = self.inspect("container", id)?;
                validate_task(self, &task, &inspected)?;
                inventory["containers"][id] = container_identity(&inspected)?;
            }
        }
        verify_inventory(self, &inventory, allow_missing)?;
        Ok(owner)
    }
    pub fn ready(&self) -> Result<Value> {
        self.pending()?;
        let cases = self.results.join("native-state/cases");
        if cases.exists() {
            let index = self.results.join("native-case-inventory.json");
            if !index.exists() {
                return Err("Unregistered native case after interrupted initialization; inspect sealed init-task output before new writes".into());
            }
            crate::history::cases(&self.results)?;
        }
        let owner = self.owner(false)?;
        if owner["inputs"] != inputs(&self.root)? {
            return Err("Deployment/application source changed since image/bootstrap; preserve current state rather than relabel old images".into());
        }
        Ok(owner)
    }
}

/// Docker does not promise Mounts array order. Preserve every mount field and
/// reject duplicate destinations; sort both fresh and previously sealed receipts.
pub(crate) fn normalize_container_identity(value: &Value) -> Result<Value> {
    let mut identity = value.clone();
    let mounts = identity["Mounts"]
        .as_array_mut()
        .ok_or("Container mounts missing")?;
    let mut destinations = BTreeSet::new();
    for mount in mounts.iter() {
        let destination = mount["Destination"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or("Mount destination missing")?;
        if !mount.is_object() || !destinations.insert(destination.to_owned()) {
            return Err("Duplicate/invalid container mount destination".into());
        }
    }
    mounts.sort_by_cached_key(Value::to_string);
    Ok(identity)
}
pub(crate) fn container_identity(v: &Value) -> Result<Value> {
    normalize_container_identity(
        &json!({"Id":v["Id"],"Name":v["Name"],"Image":v["Image"],"Labels":v["Config"]["Labels"],"Mounts":v["Mounts"],"Networks":v["NetworkSettings"]["Networks"].as_object().map(|m|m.iter().map(|(k,v)|(k.clone(),v["NetworkID"].clone())).collect::<BTreeMap<_,_>>())}),
    )
}

pub(crate) fn volume_identity(v: &Value) -> Value {
    json!({"Name":v["Name"],"CreatedAt":v["CreatedAt"],"Driver":v["Driver"],"Mountpoint":v["Mountpoint"],"Labels":v["Labels"],"Options":v["Options"]})
}

pub(crate) fn network_identity(v: &Value) -> Value {
    json!({"Id":v["Id"],"Name":v["Name"],"Created":v["Created"],"Internal":v["Internal"],"Labels":v["Labels"],"IPAM":v["IPAM"]})
}

pub(crate) fn capture_inventory(lab: &Lab) -> Result<Value> {
    let mut containers = serde_json::Map::new();
    for role in ROLES {
        let id = lab.compose(&["ps", "--all", "--quiet", role], 30)?;
        if id.len() != 64 || !id.bytes().all(|x| x.is_ascii_hexdigit()) {
            return Err("Expected one full container ID per role".into());
        }
        let v = lab.inspect("container", &id)?;
        if v["Config"]["Labels"]["com.docker.compose.project"] != lab.project
            || v["Config"]["Labels"]["com.docker.compose.service"] != role
            || v["Config"]["Image"] != IMAGE
        {
            return Err("Native role label/image mismatch".into());
        }
        containers.insert(role.into(), container_identity(&v)?);
    }
    let mut volumes = serde_json::Map::new();
    for role in &ROLES[1..] {
        let name = format!("{}_{role}", lab.project);
        let v = lab.inspect("volume", &name)?;
        if v["Labels"]["com.docker.compose.project"] != lab.project
            || v["Labels"]["com.docker.compose.volume"] != *role
            || v["CreatedAt"].as_str().is_none_or(str::is_empty)
        {
            return Err("Native volume identity missing".into());
        }
        volumes.insert(name, volume_identity(&v));
    }
    let name = format!("{}_lab", lab.project);
    let v = lab.inspect("network", &name)?;
    if v["Internal"] != true || v["Labels"]["com.docker.compose.project"] != lab.project {
        return Err("Expected an internal owned network".into());
    }
    Ok(json!({"containers":containers,"volumes":volumes,"networks":{name:network_identity(&v)}}))
}

pub(crate) fn verify_inventory(lab: &Lab, inventory: &Value, missing: bool) -> Result<()> {
    for (kind, key) in [
        ("container", "containers"),
        ("volume", "volumes"),
        ("network", "networks"),
    ] {
        let mut expected = BTreeSet::new();
        for (_, v) in inventory[key]
            .as_object()
            .ok_or("Malformed owned inventory")?
        {
            expected.insert(
                if kind == "container" {
                    v["Id"].as_str().ok_or("container ID")?
                } else {
                    v["Name"].as_str().ok_or("resource name")?
                }
                .to_owned(),
            );
        }
        let mut actual = BTreeSet::new();
        for row in lab.names(kind, true)? {
            actual.insert(
                if kind == "container" {
                    row["ID"].as_str().ok_or("container ID")?
                } else {
                    row["Name"].as_str().ok_or("resource name")?
                }
                .to_owned(),
            );
        }
        if !actual.is_subset(&expected) || !missing && actual != expected {
            return Err(format!("Unexpected/missing owned {kind}").into());
        }
        // Global name lookup fences unlabelled replacements, including partial cleanup.
        for (_, v) in inventory[key].as_object().ok_or("inventory")? {
            let name = v["Name"]
                .as_str()
                .ok_or("owned name")?
                .trim_start_matches('/');
            if lab.absent(kind, name)? {
                if missing {
                    continue;
                } else {
                    return Err("Required native resource absent".into());
                }
            }
            let observed = lab.inspect(kind, name)?;
            let identity = match kind {
                "container" => container_identity(&observed)?,
                "volume" => volume_identity(&observed),
                _ => network_identity(&observed),
            };
            let recorded = if kind == "container" {
                normalize_container_identity(v)?
            } else {
                v.clone()
            };
            if identity != recorded {
                return Err(format!("Replaced {kind} {name}; preserve foreign state").into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mount_order_is_not_identity_but_every_field_and_duplicate_is_preserved() -> Result<()> {
        let first = json!({"Type":"bind","Source":"/owned/source","Destination":"/data","RW":true,"Propagation":"rprivate","Mode":"rw"});
        let second = json!({"Type":"volume","Name":"owned-volume","Source":"/var/lib/docker/owned","Destination":"/metadata","Driver":"local","RW":true});
        let observed = json!({"Id":"owned","Config":{"Labels":{}},"Mounts":[first,second],"NetworkSettings":{"Networks":{}}});
        let canonical = container_identity(&observed)?;
        let mut old_receipt = canonical.clone();
        old_receipt["Mounts"].as_array_mut().unwrap().reverse();
        let original_bytes = serde_json::to_vec(&old_receipt)?;
        assert_eq!(canonical, normalize_container_identity(&old_receipt)?);
        assert_eq!(original_bytes, serde_json::to_vec(&old_receipt)?);
        let mut reordered = observed.clone();
        reordered["Mounts"].as_array_mut().unwrap().reverse();
        assert_eq!(canonical, container_identity(&reordered)?);
        for field in ["Type", "Source", "Destination", "RW", "Propagation", "Mode"] {
            let mut changed = observed.clone();
            changed["Mounts"][0][field] = json!("changed");
            assert_ne!(canonical, container_identity(&changed)?, "{field}");
        }
        let mut duplicate = observed.clone();
        duplicate["Mounts"]
            .as_array_mut()
            .unwrap()
            .push(first.clone());
        assert!(container_identity(&duplicate).is_err());
        let mut duplicate_receipt = old_receipt.clone();
        duplicate_receipt["Mounts"]
            .as_array_mut()
            .unwrap()
            .push(first);
        assert!(normalize_container_identity(&duplicate_receipt).is_err());
        Ok(())
    }
    #[test]
    fn inventory_accepts_old_unsorted_mount_receipt_but_refuses_real_change() -> Result<()> {
        let root = state::test_directory("mount-inventory")?;
        let id = "a".repeat(64);
        let observed = json!({"Id":id,"Name":"/fixture-init-storage","Image":"sha256:owned","Config":{"Labels":{}},"Mounts":[{"Destination":"/z","Source":"/owned/z","RW":true},{"Destination":"/a","Source":"/owned/a","RW":false}],"NetworkSettings":{"Networks":{}}});
        std::fs::write(
            root.join("inspection"),
            serde_json::to_vec(&vec![observed.clone()])?,
        )?;
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n 'container ls') echo '{{\"ID\":\"{id}\",\"Names\":\"fixture-init-storage\"}}';;\n 'container inspect') cat inspection;;\n 'volume ls'|'network ls') ;;\n *) exit 99;;\nesac\n"
        );
        let lab = Lab::fixture(root.clone(), &script)?;
        let mut receipt = container_identity(&observed)?;
        receipt["Mounts"].as_array_mut().unwrap().reverse();
        let inventory = json!({"containers":{"init-storage":receipt},"volumes":{},"networks":{}});
        verify_inventory(&lab, &inventory, false)?;
        let mut changed = observed;
        changed["Mounts"][0]["Source"] = json!("/foreign/z");
        std::fs::write(root.join("inspection"), serde_json::to_vec(&vec![changed])?)?;
        assert!(verify_inventory(&lab, &inventory, false).is_err());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn unlabelled_replacement_volume_blocks_cleanup() -> Result<()> {
        let root = state::test_directory("replacement")?;
        let lab = Lab::fixture(
            root.clone(),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> calls\ncase \"$*\" in\n 'container ls '*|'network ls '*) ;;\n 'volume ls --format '*) echo '{\"Name\":\"fixture_dn1\"}' ;;\n 'volume ls --filter '*) ;;\n 'volume inspect fixture_dn1') echo '[{\"Name\":\"fixture_dn1\",\"CreatedAt\":\"replacement\",\"Labels\":{}}]' ;;\n *) exit 99 ;;\nesac\n",
        )?;
        let v = json!({"Name":"fixture_dn1","CreatedAt":"original","Labels":{}});
        let inventory =
            json!({"containers":{},"volumes":{"fixture_dn1":volume_identity(&v)},"networks":{}});
        assert!(verify_inventory(&lab, &inventory, true).is_err());
        assert!(!std::fs::read_to_string(root.join("calls"))?.contains(" rm "));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
