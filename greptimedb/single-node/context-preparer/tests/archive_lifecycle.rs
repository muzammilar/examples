use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Output},
};

const MARKER: &[u8] = br#"{"greptime_tables_dropped":true,"victoria_series_deleted":true,"victorialogs_task_completed":"4"}"#;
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
    'ps -aq --filter label=com.docker.compose.project=greptime-fixture') response=$FAKE_CONTAINERS ;;
    'volume ls -q --filter label=com.docker.compose.project=greptime-fixture') response=$FAKE_VOLUMES ;;
    "ps -aq --filter label=com.docker.compose.project.working_dir=$(pwd -P)") response=$FAKE_DIRECTORY_CONTAINERS ;;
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

    fn run(&self, [containers, volumes, directory_containers]: [&str; 3]) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_archive-lifecycle"))
            .arg(PROJECT)
            .current_dir(self.root.path())
            .env("PATH", self.root.path())
            .env("FAKE_CONTAINERS", containers)
            .env("FAKE_VOLUMES", volumes)
            .env("FAKE_DIRECTORY_CONTAINERS", directory_containers)
            .output()
    }

    fn check_no_docker(&self) {
        assert!(!self.root.path().join("docker.calls").exists());
    }

    fn publish(&self) -> io::Result<PathBuf> {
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
        assert_eq!(fs::read(destination.join("cleanup.json"))?, MARKER);
        Ok(destination)
    }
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
    let archive = lab.publish()?;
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
        let archive = lab.publish()?;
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
        fs::read(lab.publish()?.join("journal.jsonl"))?,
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
    assert_eq!(lab.publish()?, published);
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
