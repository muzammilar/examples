use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("results")).unwrap();
        let docker = root.path().join("docker");
        fs::write(&docker, include_bytes!("fake-docker.sh")).unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn run(&self, args: &[&str], options: &[(&str, &str)]) -> Output {
        let path = env::join_paths(
            [self.0.path().to_owned()]
                .into_iter()
                .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_greptime-wal-bootstrap"))
            .current_dir(self.0.path())
            .args(args)
            .env("PATH", path)
            .env("FAKE_DOCKER_LOG", self.0.path().join("docker.log"))
            .env_remove("DOCKER_CONTEXT")
            .env_remove("DOCKER_HOST")
            .envs(options.iter().copied())
            .output()
            .unwrap()
    }

    fn commands(&self) -> String {
        fs::read_to_string(self.0.path().join("docker.log")).unwrap_or_default()
    }

    fn receipt(&self) -> PathBuf {
        self.0.path().join("results/wal-bootstrap-check.json")
    }
}

fn successful(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn prepare_creates_only_missing_topics_and_waits_for_health() {
    let lab = Fixture::new();
    successful(lab.run(&["prepare"], &[("FAKE_MISSING_TOPIC", "7")]));
    let commands = lab.commands();
    let rpk: Vec<_> = commands
        .lines()
        .filter_map(|line| line.split_once(" rpk ").map(|(_, args)| args))
        .collect();
    assert_eq!(
        rpk,
        [
            "topic list --format=json",
            "topic create kind_telemetry_wal_7 --replicas 3 --partitions 1",
            "cluster health --exit-when-healthy"
        ]
    );
    let retained = Fixture::new();
    successful(retained.run(&["prepare"], &[]));
    assert!(!retained.commands().contains("topic create"));
    assert!(retained.commands().contains("cluster health"));
}

#[test]
fn refused_daemon_or_broker_never_executes_rpk() {
    for configuration in [
        ("DOCKER_HOST", "tcp://remote.example:2375"),
        ("FAKE_CONTEXT_HOST", "ssh://remote.example"),
        ("FAKE_BROKER_RUNNING", "false"),
        ("FAKE_BROKER_PROJECT", "someone-elses-lab"),
    ] {
        let lab = Fixture::new();
        assert!(!lab.run(&["prepare"], &[configuration]).status.success());
        assert!(!lab.commands().contains(" rpk "));
    }
}

#[test]
fn unsafe_offset_zero_preserves_previous_receipt_and_blocks_admission() {
    let lab = Fixture::new();
    successful(lab.run(&["check"], &[]));
    let first = fs::read(lab.receipt()).unwrap();
    let healthy: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(healthy["safe"], true);
    assert_eq!(healthy["offset_zero"].as_object().unwrap().len(), 12);
    let status = lab.run(&["check"], &[("FAKE_UNSAFE_TOPIC", "2")]);
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("unsafe WAL initialization"));
    let latest: Value = serde_json::from_slice(&fs::read(lab.receipt()).unwrap()).unwrap();
    assert_eq!(latest["safe"], false);
    assert_eq!(latest["offset_zero"].as_object().unwrap().len(), 12);
    assert_eq!(
        latest["offset_zero"]["kind_telemetry_wal_2"],
        "0 key={\"entry_id\":0} value-bytes=399082"
    );
    let archived: Vec<_> = fs::read_dir(lab.0.path().join("results"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with("wal-bootstrap-check-before-")
        })
        .collect();
    assert_eq!(archived.len(), 1);
    assert_eq!(fs::read(archived[0].path()).unwrap(), first);
}

#[test]
fn unreadable_topics_and_linked_receipts_fail_closed() {
    let lab = Fixture::new();
    let unreadable = lab.run(&["check"], &[("FAKE_UNREADABLE_TOPIC", "4")]);
    assert!(!unreadable.status.success());
    assert!(String::from_utf8_lossy(&unreadable.stderr).contains("failed to consume topic"));
    assert!(!lab.receipt().exists());
    let outside = lab.0.path().join("outside-report");
    fs::write(&outside, b"preserve").unwrap();
    symlink(&outside, lab.receipt()).unwrap();
    let linked = lab.run(&["check"], &[]);
    assert!(!linked.status.success());
    assert!(String::from_utf8_lossy(&linked.stderr).contains("WAL receipt must be a regular file"));
    assert_eq!(fs::read(&outside).unwrap(), b"preserve");
    assert!(
        !lab.run(&["replay", lab.receipt().to_str().unwrap()], &[])
            .status
            .success()
    );
}

#[test]
fn replay_requires_the_recorded_verdict_to_match_complete_topic_evidence() {
    let lab = Fixture::new();
    successful(lab.run(&["check"], &[]));
    let receipt = lab.receipt();
    let mut retained: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let path = receipt.to_str().unwrap();
    let actual = lab.run(&["replay", path], &[]);
    assert!(actual.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&actual.stdout).unwrap(),
        retained
    );
    retained["offset_zero"]
        .as_object_mut()
        .unwrap()
        .remove("kind_telemetry_wal_7");
    fs::write(&receipt, serde_json::to_vec(&retained).unwrap()).unwrap();
    let inconsistent = lab.run(&["replay", path], &[]);
    assert!(!inconsistent.status.success());
    assert!(String::from_utf8_lossy(&inconsistent.stderr).contains("contradicts"));
}
