use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Output},
};

const MARKER: &[u8] = br#"{"greptime_tables_dropped":true,"victoria_series_deleted":true,"victorialogs_task_completed":"4"}"#;
const OWNED_MARKER: &[u8] = br#"{"compose_project":"greptime-fixture","docker_daemon_id":"daemon-fixture","greptime_tables_dropped":true,"victoria_series_deleted":true,"victorialogs_task_completed":"4"}"#;
const OWNER: &[u8] =
    br#"{"compose_project":"greptime-fixture","docker_daemon_id":"daemon-fixture"}"#;
const PROJECT: &str = "greptime-fixture";

struct Lab {
    root: tempfile::TempDir,
    results: PathBuf,
}

impl Lab {
    fn new() -> io::Result<Self> {
        let root = tempfile::tempdir()?;
        let results = root.path().join("results");
        let docker = root.path().join("docker");
        fs::write(
            &docker,
            r#"#!/bin/sh
set -eu
case "$*" in
    'info --format {{.ID}}') response=$FAKE_DAEMON ;;
    'ps -aq --filter label=com.docker.compose.project=greptime-fixture') response=$FAKE_CONTAINERS ;;
    'volume ls -q --filter label=com.docker.compose.project=greptime-fixture') response=$FAKE_VOLUMES ;;
    "ps -aq --filter label=com.docker.compose.project.working_dir=$(pwd -P)") response=$FAKE_DIRECTORY_CONTAINERS ;;
    "ps -aq --filter label=com.docker.compose.project.working_dir=$(pwd -P)/dependencies") response=$FAKE_DIRECTORY_CONTAINERS ;;
    *) exit 98 ;;
esac
printf '%s\n' "$*" >> docker.calls
if [ "$response" = error ]; then
    echo 'daemon unavailable' >&2
    exit 23
fi
printf ' %s\n' "$response"
"#,
        )?;
        fs::set_permissions(docker, fs::Permissions::from_mode(0o755))?;
        Ok(Self { root, results })
    }

    fn setup(&self) -> io::Result<()> {
        fs::create_dir(&self.results)?;
        fs::write(self.results.join("cleanup.json"), MARKER)?;
        fs::write(self.results.join("journal.jsonl"), b"journal\n")
    }

    fn setup_kind(&self) -> io::Result<()> {
        self.setup()?;
        fs::create_dir(self.root.path().join("dependencies"))?;
        let generated = self.root.path().join("config/generated");
        fs::create_dir_all(&generated)?;
        fs::write(generated.join("zone.toml"), b"local zone configuration\n")?;
        let kind = self.root.path().join("kind");
        fs::write(
            &kind,
            r#"#!/bin/sh
set -eu
test "$*" = 'get clusters'
if [ "$FAKE_KIND" = error ]; then exit 23; fi
printf '%s\n' "$FAKE_KIND"
"#,
        )?;
        fs::set_permissions(kind, fs::Permissions::from_mode(0o755))
    }

    fn start_pending(&self) -> io::Result<PathBuf> {
        let pending = self.results.join(".archive-pending");
        let payload = pending.join("payload");
        fs::create_dir_all(&payload)?;
        fs::write(
            pending.join("inventory.json"),
            br#"["archive-123","greptime-fixture",["cleanup.json","journal.jsonl"]]"#,
        )?;
        Ok(payload)
    }

    fn run_with_daemon(&self, states: [&str; 3], daemon: &str) -> io::Result<Output> {
        self.invoke(&[PROJECT], states, daemon)
    }

    fn invoke(
        &self,
        args: &[&str],
        [containers, volumes, directory_containers]: [&str; 3],
        daemon: &str,
    ) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_archive-lifecycle"))
            .args(args)
            .current_dir(self.root.path())
            .env("PATH", self.root.path())
            .env("FAKE_CONTAINERS", containers)
            .env("FAKE_VOLUMES", volumes)
            .env("FAKE_DIRECTORY_CONTAINERS", directory_containers)
            .env("FAKE_DAEMON", daemon)
            .output()
    }

    fn run(&self, states: [&str; 3]) -> io::Result<Output> {
        self.run_with_daemon(states, "daemon-fixture")
    }

    fn run_kind(&self, cluster: &str, list: &str, containers: &str) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_archive-lifecycle"))
            .args(["--kind", cluster, PROJECT])
            .current_dir(self.root.path())
            .env("PATH", self.root.path())
            .env("FAKE_CONTAINERS", "")
            .env("FAKE_VOLUMES", "")
            .env("FAKE_DIRECTORY_CONTAINERS", containers)
            .env("FAKE_KIND", list)
            .output()
    }

    fn check_no_docker(&self) {
        assert!(!self.root.path().join("docker.calls").exists());
    }

    fn publish(&self, expected_marker: &[u8]) -> io::Result<PathBuf> {
        let output = self.run([""; 3])?;
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let relative = stdout
            .strip_prefix("Previous completed lifecycle evidence preserved in ")
            .unwrap()
            .trim();
        let destination = self.root.path().join(relative);
        assert!(
            destination
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("archive-")
        );
        assert!(!self.results.join(".archive-pending").exists());
        assert_eq!(fs::read(destination.join("cleanup.json"))?, expected_marker);
        Ok(destination)
    }
}

#[test]
fn kind_archives_support_configuration_only_after_both_runtimes_are_clear() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup_kind()?;
    let generated = lab.root.path().join("config/generated");
    for (list, containers, success) in [
        ("unrelated\noperator-fixture", "", true),
        ("error", "", false),
        ("error", "support-container", true),
    ] {
        let output = lab.run_kind("operator-fixture", list, containers)?;
        assert_eq!(output.status.success(), success, "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(generated.is_dir());
        assert_eq!(fs::read(lab.results.join("cleanup.json"))?, MARKER);
    }
    let output = lab.run_kind("operator-fixture", "unrelated\noperator-fixture-old", "")?;
    assert!(output.status.success(), "{output:?}");
    assert!(!generated.exists());
    let archive = fs::read_dir(&lab.results)?.next().unwrap()?.path();
    assert_eq!(fs::read(archive.join("cleanup.json"))?, MARKER);
    assert_eq!(
        fs::read(archive.join("support-generated-config/zone.toml"))?,
        b"local zone configuration\n"
    );
    Ok(())
}

#[test]
fn kind_resumes_staged_config_only_with_its_original_cluster() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup_kind()?;
    let payload = lab.start_pending()?;
    let inventory = payload.parent().unwrap().join("inventory.json");
    fs::write(
        inventory,
        br#"["archive-123","greptime-fixture",["cleanup.json","journal.jsonl","support-generated-config"],"operator-fixture",true]"#,
    )?;
    fs::rename(
        lab.root.path().join("config/generated"),
        payload.join("support-generated-config"),
    )?;
    assert!(!lab.run_kind("different-kind", "", "")?.status.success());
    assert!(!lab.run([""; 3])?.status.success());
    lab.check_no_docker();
    assert!(
        !lab.run_kind("operator-fixture", "operator-fixture", "")?
            .status
            .success()
    );
    assert!(payload.join("support-generated-config/zone.toml").is_file());
    let output = lab.run_kind("operator-fixture", "", "")?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read(
            lab.results
                .join("archive-123/support-generated-config/zone.toml")
        )?,
        b"local zone configuration\n"
    );
    Ok(())
}

#[test]
fn kind_rejects_a_linked_config_parent_or_output_name_collision() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup_kind()?;
    let root = lab.root.path();
    let config = root.join("config");
    let relocated = root.join("other-config");
    fs::rename(&config, &relocated)?;
    symlink(&relocated, &config)?;
    assert!(!lab.run_kind("operator-fixture", "", "")?.status.success());
    assert!(relocated.join("generated/zone.toml").is_file());
    fs::remove_file(&config)?;
    fs::rename(relocated, &config)?;
    let duplicate = lab.results.join("support-generated-config");
    fs::write(&duplicate, b"earlier evidence")?;
    assert!(!lab.run_kind("operator-fixture", "", "")?.status.success());
    assert!(config.join("generated/zone.toml").is_file());
    assert_eq!(fs::read(duplicate)?, b"earlier evidence");
    assert_eq!(fs::read(lab.results.join("cleanup.json"))?, MARKER);
    assert!(!lab.results.join(".archive-pending").exists());
    Ok(())
}

#[test]
fn empty_and_already_archived_results_do_not_query_docker() -> io::Result<()> {
    let lab = Lab::new()?;
    assert!(lab.run(["error"; 3])?.status.success());
    assert!(!lab.results.exists());
    fs::create_dir(&lab.results)?;
    fs::write(lab.results.join("incomplete.json"), b"untouched")?;
    assert!(lab.run(["error"; 3])?.status.success());
    assert_eq!(fs::read(lab.results.join("incomplete.json"))?, b"untouched");
    lab.check_no_docker();
    Ok(())
}

#[test]
fn successful_archive_leaves_previous_results_and_preserves_nested_files() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    let previous = lab.results.join("archive-20261115T225915.527268");
    fs::create_dir(&previous)?;
    fs::write(previous.join("cleanup.json"), b"old snapshot")?;
    fs::create_dir(lab.results.join("readers"))?;
    fs::write(lab.results.join("readers/witness"), b"read evidence")?;
    let archive = lab.publish(MARKER)?;
    assert_eq!(fs::read(previous.join("cleanup.json"))?, b"old snapshot");
    assert_eq!(fs::read(archive.join("journal.jsonl"))?, b"journal\n");
    assert_eq!(fs::read(archive.join("readers/witness"))?, b"read evidence");
    assert_eq!(fs::read_dir(&lab.results)?.count(), 2);
    assert!(lab.run(["error"; 3])?.status.success());
    assert_eq!(
        fs::read_to_string(lab.root.path().join("docker.calls"))?
            .lines()
            .count(),
        3
    );
    Ok(())
}

#[test]
fn active_or_unavailable_docker_preserves_all_evidence() -> io::Result<()> {
    for (states, clean, checks) in [
        (["old-container-id", "error", "error"], true, 1),
        (["", "old-volume", "error"], true, 2),
        (["", "", "same-checkout-container"], true, 3),
        (["error", "", ""], false, 1),
        (["", "error", ""], false, 2),
        (["", "", "error"], false, 3),
    ] {
        let lab = Lab::new()?;
        lab.setup()?;
        let output = lab.run(states)?;
        assert_eq!(output.status.success(), clean, "{output:?}");
        assert!(output.stdout.is_empty());
        assert_eq!(fs::read(lab.results.join("cleanup.json"))?, MARKER);
        assert_eq!(fs::read(lab.results.join("journal.jsonl"))?, b"journal\n");
        assert_eq!(fs::read_dir(&lab.results)?.count(), 2);
        assert_eq!(
            fs::read_to_string(lab.root.path().join("docker.calls"))?
                .lines()
                .count(),
            checks
        );
    }
    Ok(())
}

#[test]
fn discovers_both_interrupted_move_cutpoints() -> io::Result<()> {
    for marker_moved in [false, true] {
        let lab = Lab::new()?;
        lab.setup()?;
        let payload = lab.start_pending()?;
        fs::rename(
            lab.results.join("journal.jsonl"),
            payload.join("journal.jsonl"),
        )?;
        assert!(!lab.run(["running-again", "", ""])?.status.success());
        assert_eq!(fs::read(payload.join("journal.jsonl"))?, b"journal\n");
        if marker_moved {
            fs::rename(
                lab.results.join("cleanup.json"),
                payload.join("cleanup.json"),
            )?;
        }
        fs::write(lab.results.join("unexpected.txt"), b"new evidence")?;
        assert!(!lab.run([""; 3])?.status.success());
        assert_eq!(
            fs::read(lab.results.join("unexpected.txt"))?,
            b"new evidence"
        );
        assert_eq!(fs::read(payload.join("journal.jsonl"))?, b"journal\n");
        fs::remove_file(lab.results.join("unexpected.txt"))?;
        let archive = lab.publish(MARKER)?;
        assert_eq!(archive, lab.results.join("archive-123"));
        assert_eq!(fs::read(archive.join("journal.jsonl"))?, b"journal\n");
    }
    Ok(())
}

#[test]
fn ambiguous_pending_inputs_are_preserved_for_manual_recovery() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    let payload = lab.start_pending()?;
    let output = Command::new(env!("CARGO_BIN_EXE_archive-lifecycle"))
        .arg("other-project")
        .current_dir(lab.root.path())
        .env("PATH", lab.root.path())
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("original Compose project name"));
    lab.check_no_docker();
    fs::write(payload.join("journal.jsonl"), b"other journal\n")?;
    assert!(!lab.run([""; 3])?.status.success());
    assert_eq!(fs::read(payload.join("journal.jsonl"))?, b"other journal\n");
    assert_eq!(fs::read(lab.results.join("journal.jsonl"))?, b"journal\n");
    assert_eq!(fs::read(lab.results.join("cleanup.json"))?, MARKER);
    fs::write(payload.join("cleanup.json"), MARKER)?;
    assert!(!lab.run([""; 3])?.status.success());
    assert_eq!(fs::read(payload.join("cleanup.json"))?, MARKER);
    Ok(())
}

#[test]
fn resumes_an_incomplete_plan_write_and_an_already_published_archive() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    let pending = lab.results.join(".archive-pending");
    fs::create_dir(&pending)?;
    fs::write(pending.join("inventory.tmp"), b"[\"interrupted")?;
    assert_eq!(
        fs::read(lab.publish(MARKER)?.join("journal.jsonl"))?,
        b"journal\n"
    );

    let lab = Lab::new()?;
    lab.setup()?;
    let payload = lab.start_pending()?;
    for name in ["cleanup.json", "journal.jsonl"] {
        fs::rename(lab.results.join(name), payload.join(name))?;
    }
    let published = lab.results.join("archive-123");
    fs::rename(payload, &published)?;
    assert_eq!(lab.publish(MARKER)?, published);
    assert_eq!(fs::read(published.join("journal.jsonl"))?, b"journal\n");
    assert_eq!(fs::read_dir(&lab.results)?.count(), 1);
    Ok(())
}

#[test]
fn rejects_malformed_non_boolean_and_oversized_markers_without_touching_docker() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    let large = vec![b' '; 65537];
    for invalid in [
        b"{".as_slice(),
        br#"{"greptime_tables_dropped":1}"#,
        br#"{"greptime_tables_dropped":false}"#,
        br#"{"greptime_tables_dropped":true,"compose_project":"greptime-fixture"}"#,
        br#"{"greptime_tables_dropped":true,"docker_daemon_id":"daemon-fixture"}"#,
        br#"{"greptime_tables_dropped":true,"compose_project":"greptime-fixture","docker_daemon_id":null}"#,
        br#"{"greptime_tables_dropped":true,"compose_project":"greptime-fixture","docker_daemon_id":"bad id"}"#,
        br#"{"greptime_tables_dropped":true,"compose_project":"greptime-fixture","docker_daemon_id":"daemon-fixture"}"#,
        &large,
    ] {
        fs::write(lab.results.join("cleanup.json"), invalid)?;
        assert!(!lab.run(["error"; 3])?.status.success());
        assert_eq!(fs::read(lab.results.join("cleanup.json"))?, invalid);
        assert_eq!(fs::read_dir(&lab.results)?.count(), 2);
    }
    lab.check_no_docker();
    Ok(())
}

#[test]
fn rejects_a_bound_marker_from_another_project_before_contacting_docker() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    let marker = br#"{"compose_project":"different-project","docker_daemon_id":"daemon-fixture","greptime_tables_dropped":true,"victoria_series_deleted":true,"victorialogs_task_completed":"4"}"#;
    fs::write(lab.results.join("cleanup.json"), marker)?;
    let output = lab.run(["error"; 3])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("different Compose project"));
    assert_eq!(fs::read(lab.results.join("cleanup.json"))?, marker);
    assert_eq!(fs::read_dir(&lab.results)?.count(), 2);
    lab.check_no_docker();
    Ok(())
}

#[test]
fn checks_docker_identity_before_starting_resuming_or_finalizing_an_archive() -> io::Result<()> {
    for phase in ["active", "staged", "published"] {
        let lab = Lab::new()?;
        lab.setup()?;
        fs::write(lab.results.join("cleanup.json"), OWNED_MARKER)?;
        let marker_dir = match phase {
            "active" => lab.results.clone(),
            "staged" | "published" => {
                let payload = lab.start_pending()?;
                for name in ["cleanup.json", "journal.jsonl"] {
                    fs::rename(lab.results.join(name), payload.join(name))?;
                }
                if phase == "published" {
                    let archive = lab.results.join("archive-123");
                    fs::rename(payload, &archive)?;
                    archive
                } else {
                    payload
                }
            }
            _ => unreachable!(),
        };
        let output = lab.run_with_daemon(["error"; 3], "replacement-daemon")?;
        assert!(!output.status.success(), "{phase}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("different Docker daemon"));
        assert_eq!(
            fs::read_to_string(lab.root.path().join("docker.calls"))?,
            "info --format {{.ID}}\n"
        );
        assert_eq!(fs::read(marker_dir.join("cleanup.json"))?, OWNED_MARKER);
        assert_eq!(fs::read(marker_dir.join("journal.jsonl"))?, b"journal\n");
        let archive = lab.publish(OWNED_MARKER)?;
        assert_eq!(fs::read(archive.join("journal.jsonl"))?, b"journal\n");
    }
    Ok(())
}

#[test]
fn checks_results_owner_even_before_cleanup_exists() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    fs::remove_file(lab.results.join("cleanup.json"))?;
    let owner = lab.results.join("owner.json");
    fs::write(
        &owner,
        br#"{"compose_project":"another-project","docker_daemon_id":"daemon-fixture"}"#,
    )?;
    let output = lab.run(["error"; 3])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("different Compose project"));
    lab.check_no_docker();
    fs::write(&owner, OWNER)?;
    let output = lab.run_with_daemon(["error"; 3], "other-daemon")?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("different Docker daemon"));
    assert!(lab.run(["error"; 3])?.status.success());
    assert_eq!(fs::read(owner)?, OWNER);
    assert_eq!(fs::read_dir(&lab.results)?.count(), 2);
    Ok(())
}

#[test]
fn matches_owner_and_receipt_through_archive_transitions() -> io::Result<()> {
    for phase in ["active", "staged", "published"] {
        let lab = Lab::new()?;
        lab.setup()?;
        fs::write(lab.results.join("owner.json"), OWNER)?;
        let output = lab.run(["error"; 3])?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("differs from the results owner"));
        lab.check_no_docker();
        fs::write(lab.results.join("cleanup.json"), OWNED_MARKER)?;
        if phase != "active" {
            let payload = lab.start_pending()?;
            fs::write(
                lab.results.join(".archive-pending/inventory.json"),
                br#"["archive-123","greptime-fixture",["cleanup.json","journal.jsonl","owner.json"]]"#,
            )?;
            fs::rename(lab.results.join("owner.json"), payload.join("owner.json"))?;
            if phase == "published" {
                for name in ["cleanup.json", "journal.jsonl"] {
                    fs::rename(lab.results.join(name), payload.join(name))?;
                }
                fs::rename(payload, lab.results.join("archive-123"))?;
            }
        }
        let archive = lab.publish(OWNED_MARKER)?;
        assert_eq!(fs::read(archive.join("owner.json"))?, OWNER);
        assert!(!lab.results.join("owner.json").exists());
        assert!(
            lab.run_with_daemon(["error"; 3], "new-daemon")?
                .status
                .success()
        );
    }
    Ok(())
}

#[test]
fn ownership_only_guard_leaves_pending_and_active_evidence_untouched() -> io::Result<()> {
    let lab = Lab::new()?;
    lab.setup()?;
    fs::write(lab.results.join("cleanup.json"), OWNED_MARKER)?;
    let payload = lab.start_pending()?;
    fs::rename(
        lab.results.join("journal.jsonl"),
        payload.join("journal.jsonl"),
    )?;
    let output = lab.invoke(&["--check-owner", PROJECT], ["error"; 3], "daemon-fixture")?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(lab.results.join("cleanup.json"))?, OWNED_MARKER);
    assert_eq!(fs::read(payload.join("journal.jsonl"))?, b"journal\n");
    assert!(!lab.results.join("archive-123").exists());
    assert_eq!(
        fs::read_to_string(lab.root.path().join("docker.calls"))?,
        "info --format {{.ID}}\n"
    );

    let lab = Lab::new()?;
    fs::create_dir(&lab.results)?;
    let initializer = lab.results.join(".owner.pending");
    fs::write(&initializer, OWNER)?;
    let output = lab.invoke(
        &["--check-owner", "other-project"],
        ["error"; 3],
        "daemon-fixture",
    )?;
    assert!(!output.status.success());
    assert_eq!(fs::read(initializer)?, OWNER);
    lab.check_no_docker();
    Ok(())
}

#[test]
fn refuses_links_at_the_results_root_marker_and_pending_directory() -> io::Result<()> {
    for name in [
        "results",
        "results/cleanup.json",
        "results/.archive-pending",
    ] {
        let lab = Lab::new()?;
        let foreign = tempfile::tempdir()?;
        fs::write(foreign.path().join("cleanup.json"), MARKER)?;
        let target = if name == "results/cleanup.json" {
            fs::create_dir(&lab.results)?;
            foreign.path().join("cleanup.json")
        } else {
            if name != "results" {
                lab.setup()?;
            }
            foreign.path().to_path_buf()
        };
        symlink(target, lab.root.path().join(name))?;
        assert!(!lab.run(["error"; 3])?.status.success());
        assert_eq!(fs::read_dir(foreign.path())?.count(), 1);
        assert_eq!(fs::read(foreign.path().join("cleanup.json"))?, MARKER);
        lab.check_no_docker();
    }
    Ok(())
}
