use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const PROJECT: &str = "greptime-wal-bootstrap-fixture";
const DATA_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const META_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const STARTED: &str = "2026-11-16T01:00:00Z";
const RESTARTED: &str = "2026-11-16T01:02:00Z";

struct Lab {
    root: tempfile::TempDir,
    scenario: &'static str,
    control: bool,
}

fn write(path: &Path, value: Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(&value).map_err(io::Error::other)?)
}

impl Lab {
    fn new(scenario: &'static str, control: bool) -> io::Result<Self> {
        let root = tempfile::tempdir()?;
        let fake = root.path().join("fake");
        fs::create_dir(&fake)?;
        fs::write(fake.join("docker"), include_str!("fake-docker.sh"))?;
        fs::set_permissions(fake.join("docker"), fs::Permissions::from_mode(0o755))?;
        let working_dir = root.path().canonicalize()?;
        let container = |id, role, state, mounts| {
            json!([{
                "Id": id, "Config": {"Labels": {
                    "com.docker.compose.project": PROJECT,
                    "com.docker.compose.project.working_dir": working_dir,
                    "com.docker.compose.service": role,
                }}, "State": state, "Mounts": mounts,
            }])
        };
        let state = |running, code, started| {
            json!({
                "Running": running, "ExitCode": code, "StartedAt": started,
                "OOMKilled": false, "Health": {"Status":"healthy"},
            })
        };
        let mount = |source| {
            json!([{"Type":"volume", "Destination":"/data", "RW":true,
            "Name":format!("{PROJECT}_data"), "Source":source}])
        };
        let volume = |role: &str, project, mountpoint| {
            json!([{
                "Name":format!("{PROJECT}_{role}"), "Driver":"local", "Mountpoint":mountpoint,
                "CreatedAt":STARTED, "Labels":{
                    "com.docker.compose.project":project,"com.docker.compose.volume":role,
                },
            }])
        };
        write(
            &fake.join("meta.json"),
            container(META_ID, "meta", state(true, 0, STARTED), json!([])),
        )?;
        for (phase, running, code, at, source) in [
            ("initial", true, 0, STARTED, "/data-volume"),
            ("killed", false, 137, STARTED, "/data-volume"),
            ("started", true, 0, RESTARTED, "/data-volume"),
            ("replaced", true, 0, RESTARTED, "/foreign-volume"),
        ] {
            write(
                &fake.join(format!("data-{phase}.json")),
                container(DATA_ID, "data", state(running, code, at), mount(source)),
            )?;
        }
        write(
            &fake.join("data-volume.json"),
            volume("data", PROJECT, "/data-volume"),
        )?;
        write(
            &fake.join("wal-volume.json"),
            volume("wal", PROJECT, "/wal-volume"),
        )?;
        write(
            &fake.join("foreign-volume.json"),
            volume("data", "foreign", "/foreign-volume"),
        )?;
        write(
            &fake.join("network.json"),
            json!([{"Name":format!("{PROJECT}_default"),"Labels":{
            "com.docker.compose.project":PROJECT,"com.docker.compose.network":"default"}}]),
        )?;
        write(
            &fake.join("visible.json"),
            json!({"expected_rows":2,"observed_rows":2,"missing_rows":0,"missing_ids":[],"wrong":0,"duplicates":0}),
        )?;
        write(
            &fake.join("lost.json"),
            json!({"expected_rows":2,"observed_rows":0,"missing_rows":2,"missing_ids":[0,1],"wrong":0,"duplicates":0}),
        )?;
        Ok(Self {
            root,
            scenario,
            control,
        })
    }

    fn command(&self, verb: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_greptime-wal-controller"));
        cmd.env_clear()
            .current_dir(self.root.path())
            .arg(verb)
            .env(
                "PATH",
                format!("{}/fake:/usr/bin:/bin", self.root.path().display()),
            )
            .env("WAL_PROJECT", PROJECT)
            .env("WAL_DOCKER_HOST", "unix:///tmp/fixture.sock")
            .env("DOCKER_CONTEXT", "unrelated")
            .env("CONTROL", if self.control { "1" } else { "0" })
            .env("ROWS", "2")
            .env("META_ID", META_ID)
            .env("DATA_ID", DATA_ID)
            .env("SCENARIO", self.scenario);
        cmd
    }

    fn run(&self, verb: &str) -> io::Result<Output> {
        self.command(verb).output()
    }

    fn pass(&self, verb: &str) -> io::Result<()> {
        let output = self.run(verb)?;
        assert!(
            output.status.success(),
            "{verb}: {:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn fail(&self, verb: &str, message: &str) -> io::Result<()> {
        let output = self.run(verb)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains(message),
            "{verb}: {stderr}"
        );
        Ok(())
    }

    fn prepared(&self) -> io::Result<()> {
        self.pass("infrastructure")?;
        self.pass("seed")
    }

    fn calls(&self) -> io::Result<String> {
        fs::read_to_string(self.root.path().join("fake/calls"))
    }

    fn result(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join("results").join(name)
    }
}

#[test]
fn failed_and_healthy_replay_preserve_distinct_outcomes() -> io::Result<()> {
    for control in [false, true] {
        let lab = Lab::new("normal", control)?;
        lab.prepared()?;
        lab.pass("test")?;
        if control {
            lab.pass("restart")?;
            lab.pass("guard")?;
        } else {
            lab.fail("restart", "Acknowledged data lost")?;
            lab.fail("guard", "Unsafe offset-zero")?;
        }
        let report = fs::read(lab.result("restart-result.json"))?;
        let data: Value = serde_json::from_slice(&report).map_err(io::Error::other)?;
        assert_eq!(data["bug_reproduced"], !control);
        assert_eq!(
            data["readback"]["missing_rows"],
            if control { 0 } else { 2 }
        );
        assert_eq!(data["native_exit_code"], 137);
        if !control {
            lab.pass("repair")?;
            assert_eq!(fs::read(lab.result("restart-result.json"))?, report);
        }
        lab.pass("down")?;
        lab.pass("docker-down")?;
        assert_eq!(fs::read(lab.result("restart-result.json"))?, report);
        let calls = lab.calls()?;
        assert!(calls.contains(&format!("docker kill --signal SIGKILL {DATA_ID}\n")));
        assert!(calls.contains(&format!("docker start {DATA_ID}\n")));
    }
    Ok(())
}

#[test]
fn changed_rows_refuse_readback_before_docker_calls() -> io::Result<()> {
    let lab = Lab::new("normal", false)?;
    lab.prepared()?;
    let before = lab.calls()?;
    let output = lab.command("test").env("ROWS", "1").output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Original ACK count differs"));
    assert_eq!(lab.calls()?, before);
    Ok(())
}

#[test]
fn stale_log_and_readback_cannot_qualify_as_fresh() -> io::Result<()> {
    let lab = Lab::new("stale-log", true)?;
    lab.prepared()?;
    lab.pass("restart")?;
    assert!(!fs::read_to_string(lab.result("restart-replay.log"))?.contains("01:01:59Z"));
    assert_eq!(
        lab.calls()?.matches("--since 2026-11-16T01:02:00Z").count(),
        2
    );

    let lab = Lab::new("stale-readback", false)?;
    lab.prepared()?;
    lab.fail("restart", "Verifier did not emit fresh readback")?;
    assert!(lab.result("readback.json").exists());
    assert!(!lab.result("restart-result.json").exists());
    assert!(lab.result("restart-intent.json").exists());
    Ok(())
}

#[test]
fn lost_kill_reply_and_changed_mount_preserve_evidence_and_block_retries() -> io::Result<()> {
    for (scenario, error) in [
        ("lost-kill-reply", "SIGKILL"),
        ("replacement-volume", "differs from volume receipt"),
    ] {
        let lab = Lab::new(scenario, false)?;
        lab.prepared()?;
        lab.fail("restart", error)?;
        let intent = fs::read(lab.result("restart-intent.json"))?;
        let before = lab.calls()?;
        lab.fail("restart", "Preserve existing restart-intent.json")?;
        assert!(!lab.result("restart-result.json").exists());
        assert_eq!(fs::read(lab.result("restart-intent.json"))?, intent);
        assert!(!lab.calls()?[before.len()..].contains("docker kill"));
    }
    Ok(())
}

#[test]
fn exact_named_collisions_reject_bootstrap_before_mutation() -> io::Result<()> {
    for scenario in ["foreign-volume", "foreign-network"] {
        let lab = Lab::new(scenario, false)?;
        lab.fail("infrastructure", "A fresh bootstrap requires empty")?;
        assert!(!lab.result("bootstrap-intent.json").exists());
        assert!(!lab.calls()?.contains("compose "));
    }
    Ok(())
}

#[test]
fn interrupt_stops_detached_cli_process_group() -> io::Result<()> {
    let lab = Lab::new("signal", true)?;
    lab.pass("infrastructure")?;
    let mut child = lab
        .command("status")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let running = lab.root.path().join("fake/child-started");
    while !running.exists() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            panic!("fake Docker subprocess did not start");
        }
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: child is the owned and unreaped controller process.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let output = child.wait_with_output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interrupted"));
    thread::sleep(Duration::from_millis(2100));
    assert!(!lab.root.path().join("fake/escaped-child").exists());
    Ok(())
}
