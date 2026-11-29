use crate::deployment::Lab;
use crate::process::success;
use crate::{Result, state};
use crate::{history, ownership::verify_inventory};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};
const RESERVED_SOURCES: [&str; 9] = [
    "native-state",
    "native-bootstrap-created.json",
    "native-ownership.json",
    "native-case-inventory.json",
    "native-control-case",
    "native-verified-teardown",
    "native-header.json",
    "native-image-source.sha256",
    "native-tasks",
];
fn source_names(intent: &Value) -> Result<()> {
    let expected = RESERVED_SOURCES.into_iter().collect::<BTreeSet<_>>();
    let actual = intent["sources"]
        .as_object()
        .ok_or("Cleanup source inventory")?
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err("Cleanup intent omits or adds reserved evidence sources".into());
    }
    Ok(())
}
impl Lab {
    pub(crate) fn destroy(&self) -> Result<()> {
        let pending = self.results.join("teardown-intent.json");
        if !pending.exists() && !self.results.join("native-ownership.json").exists() {
            let completed = self.results.join("native-last-cleanup.json");
            if completed.exists() {
                let previous: Value = state::read_json(&completed)?;
                if previous["docker_endpoint"] != self.endpoint
                    || previous["checkout_root"] != self.root.to_str().ok_or("root")?
                {
                    return Err(
                        "Completed cleanup belongs to another local endpoint/checkout".into(),
                    );
                }
                completed_archive(&self.results, &previous)?;
                verify_inventory(self, &previous["owner"]["inventory"], true)?;
            }
            if !self.names("container", true)?.is_empty()
                || !self.names("volume", true)?.is_empty()
                || !self.names("network", true)?.is_empty()
            {
                return Err("Unreceipted native resources remain".into());
            }
            return Ok(());
        }
        let intent: Value = if pending.exists() {
            state::regular(&pending)?;
            state::read_json(&pending)?
        } else {
            self.ready()?;
            let proof = history::verify_all(self)?;
            if fs::read_to_string(self.results.join("native-verified-teardown"))? != proof {
                return Err("Run down separately against unchanged source witnesses first".into());
            }
            let owner = self.owner(false)?;
            let names = RESERVED_SOURCES;
            let mut sources = serde_json::Map::new();
            for name in names {
                let path = self.results.join(name);
                state::real_tree(&path, false)?;
                sources.insert(
                    name.into(),
                    if path.is_dir() {
                        json!({"tree":history::tree_files(&path)?})
                    } else {
                        json!({"sha256":state::hash_file(&path)?})
                    },
                );
            }
            let archive = format!(
                "native-retired/{}",
                owner["generation"].as_str().ok_or("generation")?
            );
            if self.results.join(&archive).exists() {
                return Err("Archive path already exists without cleanup reservation".into());
            }
            let v = json!({"project":self.project,"checkout_root":self.root,"docker_endpoint":self.endpoint,"owner":owner,"sources":sources,"archive":archive,"source_proof":proof});
            state::write_json_once(&pending, &v)?;
            v
        };
        if intent["docker_endpoint"] != self.endpoint
            || intent["checkout_root"] != self.root.to_str().ok_or("root")?
            || intent["project"] != self.project
        {
            return Err("Cleanup intent is for another namespace".into());
        }
        source_names(&intent)?;
        let archive_name = intent["archive"].as_str().ok_or("archive")?;
        let expected = format!(
            "native-retired/{}",
            intent["owner"]["generation"].as_str().ok_or("generation")?
        );
        if archive_name != expected {
            return Err("Invalid archive intent path".into());
        }
        let archive = self.results.join(archive_name);
        state::real_tree(&archive, true)?;
        let parent = archive.parent().ok_or("archive parent")?;
        fs::create_dir_all(parent)?;
        if !archive.exists() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&archive)?;
            fs::File::open(parent)?.sync_all()?;
        }
        let owner_path = archive.join("archive-owner.json");
        state::write_json_once(
            &owner_path,
            &json!({"project":self.project,"generation":intent["owner"]["generation"],"intent":intent}),
        )?;
        validate_archive(&self.results, &archive, &intent)?;
        verify_inventory(self, &intent["owner"]["inventory"], true)?;
        // Deletion is by immutable container/network ID, never Compose name matching.
        for (_, v) in intent["owner"]["inventory"]["containers"]
            .as_object()
            .ok_or("containers")?
        {
            let id = v["Id"].as_str().ok_or("container ID")?;
            if !self.absent("container", id)? {
                success(
                    self.docker(&["container", "rm", "--force", id], 90)?,
                    "remove owned container",
                )?;
            }
        }
        verify_inventory(self, &intent["owner"]["inventory"], true)?;
        for (name, _) in intent["owner"]["inventory"]["volumes"]
            .as_object()
            .ok_or("volumes")?
        {
            if !self.absent("volume", name)? {
                success(
                    self.docker(&["volume", "rm", name], 30)?,
                    "remove owned volume",
                )?;
            }
        }
        for (_, v) in intent["owner"]["inventory"]["networks"]
            .as_object()
            .ok_or("networks")?
        {
            let id = v["Id"].as_str().ok_or("network ID")?;
            if !self.absent("network", id)? {
                success(
                    self.docker(&["network", "rm", id], 30)?,
                    "remove owned network",
                )?;
            }
        }
        for kind in ["container", "volume", "network"] {
            if !self.names(kind, true)?.is_empty() {
                return Err("Owned native resources remain after deletion".into());
            }
        }
        // Native image is an immutable ID created by this checkout; retain rather than
        // remove if other containers/tags now reference it. It is a cache, not data.
        let image = intent["owner"]["workload_image"].as_str().ok_or("image")?;
        let images = success(
            self.docker(&["image", "ls", "--no-trunc", "--quiet"], 30)?,
            "enumerate local images",
        )?;
        if images.lines().any(|x| x == image) {
            let references = self.names("container", false)?;
            if references.iter().any(|x| x["Image"] == image) {
                return Err("Workload image is in use; preserve it and cleanup intent".into());
            }
            success(
                self.docker(&["image", "rm", image], 30)?,
                "remove own immutable workload image",
            )?;
        }
        validate_archive(&self.results, &archive, &intent)?;
        for (name, _) in intent["sources"].as_object().ok_or("sources")? {
            let from = self.results.join(name);
            let to = archive.join(name);
            if from.exists() {
                if to.exists() {
                    return Err(
                        "Both active and archive evidence exist; inspect without clobbering".into(),
                    );
                }
                fs::rename(&from, &to)?;
                fs::File::open(&self.results)?.sync_all()?;
                fs::File::open(&archive)?.sync_all()?;
            }
        }
        state::write_json_once(
            &archive.join("cleanup-complete.json"),
            &json!({"passed":true,"project":self.project,"source_proof":intent["source_proof"],"scope":"Exact native resource identities absent; preserved journal archive, not physical power-loss proof"}),
        )?;
        state::write_json_once(&archive.join("teardown-intent.json"), &intent)?;
        state::replace_file(
            &self.results.join("native-last-cleanup.json"),
            &serde_json::to_vec_pretty(&intent)?,
        )?;
        state::remove(&pending)?;
        Ok(())
    }
}

pub(crate) fn validate_archive(results: &Path, archive: &Path, intent: &Value) -> Result<()> {
    let sources = intent["sources"].as_object().ok_or("archive sources")?;
    let allowed: BTreeSet<_> = sources
        .keys()
        .map(String::as_str)
        .chain([
            "archive-owner.json",
            "cleanup-complete.json",
            "teardown-intent.json",
        ])
        .collect();
    for e in fs::read_dir(archive)? {
        let p = e?.path();
        let name = p
            .file_name()
            .ok_or("archive file")?
            .to_str()
            .ok_or("archive UTF8")?;
        let m = fs::symlink_metadata(&p)?;
        if staging(name) && m.is_file() {
            continue;
        }
        if !allowed.contains(name)
            || m.file_type().is_symlink()
            || (!sources.contains_key(name) && !m.is_file())
        {
            return Err("Unrelated or linked archive content; refuse adoption".into());
        }
    }
    for (name, expected) in [
        (
            "archive-owner.json",
            json!({"project":intent["project"],"generation":intent["owner"]["generation"],"intent":intent}),
        ),
        ("teardown-intent.json", intent.clone()),
        (
            "cleanup-complete.json",
            json!({"passed":true,"project":intent["project"],"source_proof":intent["source_proof"],"scope":"Exact native resource identities absent; preserved journal archive, not physical power-loss proof"}),
        ),
    ] {
        let path = archive.join(name);
        if path.exists() {
            let actual: Value = state::read_json(&path)?;
            if actual != expected {
                return Err("Existing archive receipt differs from reserved cleanup intent".into());
            }
        }
    }
    for (name, expected) in sources {
        if name.contains('/') || name == "." || name == ".." {
            return Err("Unsafe archive source name".into());
        }
        let active = results.join(name);
        let retained = archive.join(name);
        match (active.exists(), retained.exists()) {
            (true, false) | (false, true) => {}
            _ => {
                return Err(format!(
                    "Archive source {name} must exist in exactly one owned location"
                )
                .into());
            }
        }
        let p = if active.exists() { active } else { retained };
        let actual = if expected.get("tree").is_some() {
            json!({"tree":history::tree_files(&p)?})
        } else {
            json!({"sha256":state::hash_file(&p)?})
        };
        if actual != *expected {
            return Err(format!("Reserved evidence changed: {name}").into());
        }
    }
    if sources.contains_key("native-ownership.json") {
        let active = results.join("native-ownership.json");
        let path = if active.exists() {
            active
        } else {
            archive.join("native-ownership.json")
        };
        let original: Value = state::read_json(&path)?;
        if original != intent["owner"] {
            return Err("Cleanup intent does not bind the original ownership receipt".into());
        }
        let active = results.join("native-verified-teardown");
        let path = if active.exists() {
            active
        } else {
            archive.join("native-verified-teardown")
        };
        state::regular(&path)?;
        if fs::read_to_string(path)? != intent["source_proof"].as_str().ok_or("Source proof")? {
            return Err("Cleanup source proof differs from original verified receipt".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pending_archive_rejects_missing_or_changed_evidence() -> Result<()> {
        let root = state::test_directory("archive")?;
        let a = root.join("archive");
        fs::create_dir(&a)?;
        fs::write(root.join("witness"), b"ack")?;
        let i = json!({"sources":{"witness":{"sha256":state::hash_file(&root.join("witness"))?}}});
        validate_archive(&root, &a, &i)?;
        fs::rename(root.join("witness"), a.join("witness"))?;
        validate_archive(&root, &a, &i)?;
        fs::remove_file(a.join("witness"))?;
        assert!(validate_archive(&root, &a, &i).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn evidence_root_symlink_is_not_followed() -> Result<()> {
        let root = state::test_directory("link")?;
        fs::create_dir(root.join("source"))?;
        std::os::unix::fs::symlink(root.join("source"), root.join("linked"))?;
        assert!(history::tree_files(&root.join("linked")).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;
    #[test]
    fn pending_teardown_rejects_endpoint_switch_without_resource_calls() -> Result<()> {
        let root = state::test_directory("teardown-endpoint")?;
        let lab = Lab::fixture(root.clone(), "#!/bin/sh\necho called >> calls\nexit 99\n")?;
        state::write_json_once(
            &lab.results.join("teardown-intent.json"),
            &json!({"project":"fixture","checkout_root":root,"docker_endpoint":"unix:///other"}),
        )?;
        assert!(lab.destroy().is_err());
        assert!(!root.join("calls").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

fn staging(name: &str) -> bool {
    let Some(suffix) = name
        .strip_prefix(".controller-publication-")
        .or_else(|| name.strip_prefix(".controller-"))
    else {
        return false;
    };
    let parts = suffix.split('-').collect::<Vec<_>>();
    parts.len() == 3
        && parts
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
#[cfg(test)]
mod archive_shape_tests {
    use super::*;
    #[test]
    fn reserved_receipt_directory_blocks_before_any_deletion() -> Result<()> {
        let root = state::test_directory("archive-shape")?;
        let archive = root.join("archive");
        fs::create_dir(&archive)?;
        fs::write(root.join("witness"), b"ack")?;
        let i = json!({"sources":{"witness":{"sha256":state::hash_file(&root.join("witness"))?}}});
        fs::create_dir(archive.join("cleanup-complete.json"))?;
        assert!(validate_archive(&root, &archive, &i).is_err());
        assert_eq!(fs::read(root.join("witness"))?, b"ack");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

fn completed_archive(results: &Path, intent: &Value) -> Result<()> {
    source_names(intent)?;
    let name = intent["archive"].as_str().ok_or("Completed archive name")?;
    let expected = format!(
        "native-retired/{}",
        intent["owner"]["generation"]
            .as_str()
            .ok_or("Completed generation")?
    );
    if name != expected {
        return Err("Completed cleanup archive does not match its original generation".into());
    }
    let archive = results.join(name);
    state::real_tree(&archive, false)?;
    for file in [
        "archive-owner.json",
        "cleanup-complete.json",
        "teardown-intent.json",
    ] {
        state::regular(&archive.join(file))?;
    }
    validate_archive(results, &archive, intent)?;
    if history::proof(&archive)?
        != intent["source_proof"]
            .as_str()
            .ok_or("Completed source proof")?
    {
        return Err(
            "Completed archive no longer satisfies its original case inventory/source proof".into(),
        );
    }
    Ok(())
}
#[cfg(test)]
mod completed_tests {
    use super::*;
    #[test]
    fn repeated_cleanup_rejects_a_lost_archive_before_resource_calls() -> Result<()> {
        let root = state::test_directory("completed-archive")?;
        let lab = Lab::fixture(root.clone(), "#!/bin/sh\ntouch called\nexit 99\n")?;
        let intent = json!({"docker_endpoint":lab.endpoint,"checkout_root":lab.root,"archive":"native-retired/generation","owner":{"generation":"generation","inventory":{"containers":{},"volumes":{},"networks":{}}},"sources":{},"source_proof":"original"});
        state::write_json_once(&lab.results.join("native-last-cleanup.json"), &intent)?;
        assert!(lab.destroy().is_err());
        assert!(!root.join("called").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn completed_archive_revalidates_original_case_inventory() -> Result<()> {
        let root = state::test_directory("completed-witness")?;
        let archive = root.join("native-retired/g");
        fs::create_dir_all(&archive)?;
        let case = archive.join("native-state/cases/run-1");
        fs::create_dir_all(&case)?;
        state::write_json_once(
            &case.join("fixture.json"),
            &json!({"run":"run-1","objects":1,"payload_bytes":64}),
        )?;
        let item =
            json!({"key":"cases/run-1/object-0000000000000000","bytes":64,"sha256":"0".repeat(64)});
        fs::write(
            case.join("writer.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"outcome":"invoked","item":item}),
                json!({"outcome":"ack","item":item})
            ),
        )?;
        state::write_json_once(
            &case.join("writer-done.json"),
            &json!({"attempted":1,"acknowledged":1,"ambiguous":0}),
        )?;
        fs::write(
            case.join("live-reader.jsonl"),
            "{\"kind\":\"old\",\"result\":\"ok\"}\n{\"kind\":\"recent\",\"result\":\"ok\"}\n",
        )?;
        state::write_json_once(
            &case.join("case-status.json"),
            &json!({"passed":true,"kind":"om-failover"}),
        )?;
        history::seal_case(&case)?;
        let owner = json!({"generation":"g"});
        state::write_json_once(&archive.join("native-ownership.json"), &owner)?;
        state::write_json_once(
            &archive.join("native-case-inventory.json"),
            &json!({"generation":"g","cases":{"run-1":{"kind":"om-failover"}}}),
        )?;
        for name in [
            "native-bootstrap-created.json",
            "native-control-case",
            "native-header.json",
            "native-image-source.sha256",
        ] {
            fs::write(archive.join(name), "fixture")?;
        }
        fs::create_dir(archive.join("native-tasks"))?;
        let proof = history::proof(&archive)?;
        fs::write(archive.join("native-verified-teardown"), &proof)?;
        let mut sources = serde_json::Map::new();
        for name in RESERVED_SOURCES {
            let p = archive.join(name);
            sources.insert(
                name.into(),
                if p.is_dir() {
                    json!({"tree":history::tree_files(&p)?})
                } else {
                    json!({"sha256":state::hash_file(&p)?})
                },
            );
        }
        let intent = json!({"project":"fixture","owner":owner,"archive":"native-retired/g","source_proof":proof,"sources":sources});
        state::write_json_once(
            &archive.join("archive-owner.json"),
            &json!({"project":"fixture","generation":"g","intent":intent}),
        )?;
        state::write_json_once(&archive.join("teardown-intent.json"), &intent)?;
        state::write_json_once(
            &archive.join("cleanup-complete.json"),
            &json!({"passed":true,"project":"fixture","source_proof":proof,"scope":"Exact native resource identities absent; preserved journal archive, not physical power-loss proof"}),
        )?;
        completed_archive(&root, &intent)?;
        fs::remove_file(case.join("writer.jsonl"))?;
        assert!(completed_archive(&root, &intent).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
