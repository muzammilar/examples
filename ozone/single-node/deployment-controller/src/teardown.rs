use crate::{Result, checks, ownership::Inventory, state};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

const SOURCES: [&str; 5] = [
    "cases",
    "case",
    "owner.json",
    "infrastructure.json",
    "verified-down",
];

fn source_shape(path: &Path, name: &str) -> Result<bool> {
    let kind = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if name == "cases" {
        if !kind.is_dir() {
            return Err("Cases evidence must be a real directory".into());
        }
        case_tree(path)?;
    } else if !kind.is_file() {
        return Err(format!(
            "Teardown evidence must be a regular file: {}",
            path.display()
        )
        .into());
    }
    Ok(true)
}

fn case_tree(directory: &Path) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            case_tree(&entry.path())?;
        } else if !kind.is_file() {
            return Err(format!("Non-regular case evidence: {}", entry.path().display()).into());
        }
    }
    Ok(())
}

fn reserved_staging_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(".controller-") else {
        return false;
    };
    let mut fields = suffix.split('-');
    (0..3).all(|_| {
        fields.next().is_some_and(|field| {
            !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit())
        })
    }) && fields.next().is_none()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Intent {
    pub inventory: Inventory,
    pub proof: String,
    pub case: String,
    pub archive: String,
}

impl Intent {
    pub fn reserve(results: &Path, inventory: Inventory, proof: String) -> Result<Self> {
        for name in SOURCES {
            if !source_shape(&results.join(name), name)? {
                return Err(format!("Missing teardown source {name}").into());
            }
        }
        let case = fs::read_to_string(results.join("case"))?.trim().to_owned();
        checks::run_name(&case)?;
        let archive = state::unique_name()?;
        let intent = Self {
            inventory,
            proof,
            case,
            archive,
        };
        let destination = intent.destination(results)?;
        fs::create_dir_all(destination.parent().ok_or("Missing archive parent")?)?;
        fs::create_dir(&destination)?;
        state::write_json_once(&destination.join("archive-owner.json"), &intent)?;
        File::open(destination.parent().ok_or("Missing archive parent")?)?.sync_all()?;
        state::write_json_once(&results.join("teardown.json"), &intent)?;
        intent.validate_source(results)?;
        Ok(intent)
    }

    fn destination(&self, results: &Path) -> Result<PathBuf> {
        if self.archive.is_empty()
            || !self
                .archive
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
        {
            return Err("Invalid archive destination".into());
        }
        Ok(results.join("retired").join(&self.archive))
    }

    fn source(&self, results: &Path, name: &str) -> Result<PathBuf> {
        let current = results.join(name);
        let archived = self.destination(results)?.join(name);
        match (
            source_shape(&current, name)?,
            source_shape(&archived, name)?,
        ) {
            (true, false) => Ok(current),
            (false, true) => Ok(archived),
            _ => Err(
                format!("Missing or duplicated teardown source {name}; preserve evidence").into(),
            ),
        }
    }

    pub fn validate_source(&self, results: &Path) -> Result<()> {
        let destination = self.destination(results)?;
        if !fs::symlink_metadata(&destination)?.file_type().is_dir() {
            return Err("Archive must be a real directory".into());
        }
        // Validate every active/archived source before reading any receipt or
        // witness. Matching bytes through a symlink do not make an owned archive.
        for name in SOURCES {
            self.source(results, name)?;
        }
        for name in ["archive-owner.json", "report.json"] {
            if !source_shape(&destination.join(name), name)? && name == "archive-owner.json" {
                return Err("Missing archive ownership receipt".into());
            }
        }
        let owner: Self = state::read_json(&destination.join("archive-owner.json"))?;
        if &owner != self {
            return Err("Archive belongs to another teardown".into());
        }
        for entry in fs::read_dir(&destination)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "Invalid archive entry")?;
            if reserved_staging_name(&name) {
                if !entry.file_type()?.is_file() {
                    return Err("Private archive staging must be a regular file".into());
                }
                // A crash before/after immutable receipt publication may leave
                // partial bytes here. Retain them without reading or using them.
                continue;
            }
            if name != "archive-owner.json"
                && name != "report.json"
                && !SOURCES.contains(&name.as_str())
            {
                return Err("Unknown archive content; refuse adoption".into());
            }
        }
        let case = fs::read_to_string(self.source(results, "case")?)?;
        if case.trim() != self.case {
            return Err("Source case differs from teardown intent".into());
        }
        checks::run_name(&self.case)?;
        let corpus = self.source(results, "cases")?.join(&self.case);
        checks::complete_writer(
            &self.case,
            &state::read_json(&corpus.join("fixture.json"))?,
            &state::read_json(&corpus.join("writer-done.json"))?,
        )?;
        if state::witness_hash(&corpus)? != self.proof
            || fs::read_to_string(self.source(results, "verified-down")?)? != self.proof
        {
            return Err("Teardown source proof changed".into());
        }
        let roles = state::read_json::<std::collections::BTreeMap<String, String>>(
            &self.source(results, "owner.json")?,
        )?;
        if roles != self.inventory.containers
            || Inventory::read(&self.source(results, "infrastructure.json")?)? != self.inventory
        {
            return Err("Teardown ownership changed".into());
        }
        Ok(())
    }

    pub fn archive_sources(&self, results: &Path) -> Result<()> {
        self.validate_source(results)?;
        let destination = self.destination(results)?;
        for name in SOURCES {
            let source = self.source(results, name)?;
            if source == results.join(name) {
                fs::rename(source, destination.join(name))?;
                File::open(&destination)?.sync_all()?;
                File::open(results)?.sync_all()?;
            }
        }
        self.validate_source(results)?;
        Ok(())
    }

    pub fn finish(&self, results: &Path, report: &Path) -> Result<()> {
        self.finish_with(results, report, state::replace_file)
    }

    fn finish_with(
        &self,
        results: &Path,
        report: &Path,
        publish: impl FnOnce(&Path, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.validate_source(results)?;
        if SOURCES.iter().any(|name| results.join(name).exists()) {
            return Err("Source archival must complete before publishing its result".into());
        }
        let summary = serde_json::json!({"ozone":"2.2.2","layout":"OBJECT_STORE","replication":"RATIS/ONE","acknowledged_objects":10,"value_bytes_each":1024,"exact_body_readback":true,"benchmarked":false,"owned_volumes_removed":true,"controller":"Rust","case":self.case,"source_sha256":self.proof,"evidence_archive":format!("results/retired/{}",self.archive)});
        let archived_report = self.destination(results)?.join("report.json");
        state::write_json_once(&archived_report, &summary)?;
        publish(report, &fs::read(archived_report)?)?;
        state::write_json_once(&results.join("cleanup-complete.json"), self)?;
        match fs::remove_file(results.join("teardown.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        File::open(results)?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn fixture() -> Result<(PathBuf, Intent)> {
        let root = state::test_directory("teardown")?;
        let corpus = root.join("cases/run-1");
        fs::create_dir_all(&corpus)?;
        fs::write(root.join("case"), "run-1")?;
        fs::write(
            corpus.join("fixture.json"),
            r#"{"run":"run-1","objects":10,"payload_bytes":1024}"#,
        )?;
        fs::write(
            corpus.join("writer-done.json"),
            r#"{"attempted":10,"acknowledged":10,"ambiguous":0}"#,
        )?;
        fs::write(corpus.join("writer.jsonl"), "original ACK history\n")?;
        let inventory = Inventory {
            containers: BTreeMap::new(),
            volumes: BTreeMap::new(),
            networks: BTreeMap::new(),
        };
        state::write_json_once(&root.join("owner.json"), &inventory.containers)?;
        state::write_json_once(&root.join("infrastructure.json"), &inventory)?;
        let proof = state::witness_hash(&corpus)?;
        state::write_once(&root.join("verified-down"), proof.as_bytes())?;
        let intent = Intent::reserve(&root, inventory, proof)?;
        Ok((root, intent))
    }

    #[test]
    fn archive_retries_every_crash_boundary_without_losing_source_proof() -> Result<()> {
        for moved in 0..=SOURCES.len() {
            let (root, intent) = fixture()?;
            let archive = intent.destination(&root)?;
            for name in &SOURCES[..moved] {
                fs::rename(root.join(name), archive.join(name))?;
            }
            let reloaded: Intent = state::read_json(&root.join("teardown.json"))?;
            reloaded.validate_source(&root)?;
            reloaded.archive_sources(&root)?;
            reloaded.finish(&root, &root.join("SMOKE.json"))?;
            reloaded.validate_source(&root)?;
            assert!(!root.join("teardown.json").exists());
            assert!(root.join("cleanup-complete.json").exists());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn report_publication_retries_before_and_during_atomic_replacement() -> Result<()> {
        for partially_written in [false, true] {
            let (root, intent) = fixture()?;
            let report = root.join("SMOKE.json");
            fs::write(&report, "previous complete report")?;
            intent.archive_sources(&root)?;
            assert!(
                intent
                    .finish_with(&root, &report, |path, body| {
                        if partially_written {
                            // Model interruption while the publisher is writing its
                            // private temporary, before atomic rename commits it.
                            fs::write(
                                path.with_extension("interrupted-temporary"),
                                &body[..body.len() / 2],
                            )?;
                        }
                        Err("injected report publication interruption".into())
                    })
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&report)?, "previous complete report");
            assert!(root.join("teardown.json").exists());
            assert!(!root.join("cleanup-complete.json").exists());
            let resumed: Intent = state::read_json(&root.join("teardown.json"))?;
            resumed.finish(&root, &report)?;
            let published: serde_json::Value = state::read_json(&report)?;
            assert_eq!(published["source_sha256"], intent.proof);
            assert_eq!(published["case"], "run-1");
            resumed.finish(&root, &report)?;
            // A completed receipt from the previous implementation also repairs
            // a missing/stale report, instead of returning a false success.
            fs::write(&report, "stale")?;
            resumed.finish(&root, &report)?;
            assert_eq!(state::read_json::<serde_json::Value>(&report)?, published);
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn foreign_archive_and_changed_acknowledgements_block_cleanup() -> Result<()> {
        let (root, intent) = fixture()?;
        fs::write(intent.destination(&root)?.join("foreign"), "do not delete")?;
        assert!(intent.validate_source(&root).is_err());
        fs::remove_file(intent.destination(&root)?.join("foreign"))?;
        fs::write(root.join("cases/run-1/writer.jsonl"), "changed")?;
        assert!(intent.archive_sources(&root).is_err());
        assert!(root.join("owner.json").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn matching_external_source_links_block_cleanup_until_restored() -> Result<()> {
        for archived in [false, true] {
            for name in SOURCES {
                let (root, intent) = fixture()?;
                if archived {
                    intent.archive_sources(&root)?;
                }
                let path = if archived {
                    intent.destination(&root)?.join(name)
                } else {
                    root.join(name)
                };
                let outside = state::test_directory("external-source-sentinel")?;
                let external = outside.join(name);
                fs::write(outside.join("sentinel"), "unrelated external data")?;
                fs::rename(&path, &external)?;
                let original = if name == "cases" {
                    state::witness_hash(&external.join("run-1"))?.into_bytes()
                } else {
                    fs::read(&external)?
                };
                let pending = fs::read(root.join("teardown.json"))?;
                std::os::unix::fs::symlink(&external, &path)?;
                assert!(
                    intent.archive_sources(&root).is_err(),
                    "accepted {name} symlink (archived={archived})"
                );
                assert!(fs::symlink_metadata(&path)?.file_type().is_symlink());
                assert_eq!(fs::read(root.join("teardown.json"))?, pending);
                assert_eq!(
                    fs::read_to_string(outside.join("sentinel"))?,
                    "unrelated external data"
                );
                let retained = if name == "cases" {
                    state::witness_hash(&external.join("run-1"))?.into_bytes()
                } else {
                    fs::read(&external)?
                };
                assert_eq!(retained, original);
                fs::remove_file(&path)?;
                fs::rename(external, path)?;
                intent.archive_sources(&root)?;
                intent.finish(&root, &root.join("SMOKE.json"))?;
                fs::remove_dir_all(root)?;
                fs::remove_dir_all(outside)?;
            }
        }
        Ok(())
    }

    #[test]
    fn nested_case_links_and_fifos_are_rejected_without_reading_them() -> Result<()> {
        for archived in [false, true] {
            for name in [
                "run-1",
                "run-1/fixture.json",
                "run-1/writer.jsonl",
                "run-1/writer-done.json",
            ] {
                let (root, intent) = fixture()?;
                if archived {
                    intent.archive_sources(&root)?;
                }
                let cases = if archived {
                    intent.destination(&root)?.join("cases")
                } else {
                    root.join("cases")
                };
                let path = cases.join(name);
                let outside = state::test_directory("nested-external-sentinel")?;
                let external = outside.join("original");
                fs::write(outside.join("sentinel"), "preserve")?;
                fs::rename(&path, &external)?;
                std::os::unix::fs::symlink(&external, &path)?;
                assert!(intent.archive_sources(&root).is_err());
                assert!(root.join("teardown.json").is_file());
                assert!(fs::symlink_metadata(&path)?.file_type().is_symlink());
                assert_eq!(fs::read_to_string(outside.join("sentinel"))?, "preserve");
                fs::remove_file(&path)?;
                fs::rename(external, path)?;
                let pipe = cases.join("unexpected-fifo");
                assert!(
                    std::process::Command::new("mkfifo")
                        .arg(&pipe)
                        .status()?
                        .success()
                );
                assert!(intent.archive_sources(&root).is_err());
                assert!(root.join("teardown.json").is_file());
                fs::remove_file(pipe)?;
                intent.archive_sources(&root)?;
                intent.finish(&root, &root.join("SMOKE.json"))?;
                fs::remove_dir_all(root)?;
                fs::remove_dir_all(outside)?;
            }
        }
        Ok(())
    }

    #[test]
    fn regular_hardlinked_source_receipts_remain_valid() -> Result<()> {
        let (root, intent) = fixture()?;
        let outside = state::test_directory("hardlink-source")?;
        fs::hard_link(root.join("owner.json"), outside.join("owner"))?;
        intent.archive_sources(&root)?;
        intent.finish(&root, &root.join("SMOKE.json"))?;
        assert_eq!(
            state::read_json::<serde_json::Value>(&outside.join("owner"))?,
            serde_json::json!({})
        );
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(outside)?;
        Ok(())
    }

    #[test]
    fn interrupted_private_report_staging_is_retained_but_never_published() -> Result<()> {
        let (root, intent) = fixture()?;
        intent.archive_sources(&root)?;
        let staging = intent
            .destination(&root)?
            .join(format!(".controller-{}", state::unique_name()?));
        fs::write(&staging, b"{partial unpublished report")?;
        let pending = fs::read(root.join("teardown.json"))?;
        intent.validate_source(&root)?;
        assert_eq!(fs::read(root.join("teardown.json"))?, pending);
        intent.finish(&root, &root.join("SMOKE.json"))?;
        assert_eq!(fs::read(&staging)?, b"{partial unpublished report");
        let report: serde_json::Value = state::read_json(&root.join("SMOKE.json"))?;
        assert_eq!(report["source_sha256"], intent.proof);
        intent.finish(&root, &root.join("SMOKE.json"))?;
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn staging_symlinks_and_unknown_names_still_block_cleanup() -> Result<()> {
        let (root, intent) = fixture()?;
        intent.archive_sources(&root)?;
        let archive = intent.destination(&root)?;
        for name in [
            ".controller-",
            ".controller---",
            ".controller-1-2",
            ".controller-1-2-3-extra",
        ] {
            let unknown = archive.join(name);
            fs::write(&unknown, "not a reserved staging filename")?;
            assert!(intent.validate_source(&root).is_err());
            fs::remove_file(unknown)?;
        }
        let external = state::test_directory("private-staging-sentinel")?;
        fs::write(external.join("sentinel"), "preserve")?;
        let staging = archive.join(".controller-123-456-0");
        std::os::unix::fs::symlink(external.join("sentinel"), &staging)?;
        assert!(intent.finish(&root, &root.join("SMOKE.json")).is_err());
        assert!(root.join("teardown.json").is_file());
        assert!(!root.join("cleanup-complete.json").exists());
        assert_eq!(fs::read_to_string(external.join("sentinel"))?, "preserve");
        fs::remove_file(&staging)?;
        fs::create_dir(&staging)?;
        assert!(intent.validate_source(&root).is_err());
        fs::remove_dir(staging)?;
        intent.finish(&root, &root.join("SMOKE.json"))?;
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(external)?;
        Ok(())
    }
}
