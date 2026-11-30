mod docker;
mod evidence;

use chrono::{SecondsFormat, Utc};
use docker::{Container, Docker, Result, fresh_log_evidence, invalid, parse_json, time};
use evidence::{Evidence, Readback};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

const TOPIC: &str = "bootstrap_repro_0";
const NOOP: &str = "0 key= value-bytes=0";

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

#[derive(Deserialize, Serialize)]
struct Session {
    project: String,
    daemon: String,
    healthy_control: bool,
}

impl Session {
    fn read(docker: &Docker, evidence: &Evidence, control: bool) -> Result<Self> {
        let session: Self = evidence.read("bootstrap-intent.json")?;
        if session.project != docker.project
            || session.healthy_control != control
            || session.daemon != docker.daemon()?
        {
            return Err(invalid(
                "Bootstrap intent belongs to a different project, mode or daemon",
            ));
        }
        Ok(session)
    }
}

#[derive(Deserialize, Serialize)]
struct Bootstrap {
    healthy_control: bool,
    at: String,
    meta_id: String,
    meta_started: String,
    wal_volume: Value,
}

impl Bootstrap {
    fn require(docker: &Docker, evidence: &Evidence, control: bool) -> Result<()> {
        Session::read(docker, evidence, control)?;
        let bootstrap: Self = evidence.read("mode.json")?;
        let meta = docker.service("meta")?;
        if bootstrap.healthy_control != control
            || meta.id != bootstrap.meta_id
            || !meta.healthy()
            || meta.started()? != bootstrap.meta_started
            || docker.volume(&format!("{}_wal", docker.project), "wal")? != bootstrap.wal_volume
        {
            return Err(invalid("The initialized metadata or WAL volume changed"));
        }
        Ok(())
    }
}

fn topic_present(docker: &Docker) -> Result<bool> {
    let output = docker.get(
        true,
        &["exec", "-T", "wal", "rpk", "topic", "list", "--format=json"],
    )?;
    let topics: Vec<Value> = parse_json(&output)?;
    Ok(topics.iter().any(|topic| topic["name"] == TOPIC))
}

fn create_topic(docker: &Docker) -> Result<()> {
    docker.get(
        true,
        &[
            "exec",
            "-T",
            "wal",
            "rpk",
            "topic",
            "create",
            TOPIC,
            "--replicas",
            "1",
            "--partitions",
            "1",
        ],
    )?;
    Ok(())
}

fn offset_zero(docker: &Docker) -> Result<String> {
    let args = [
        "exec",
        "-T",
        "wal",
        "rpk",
        "topic",
        "consume",
        TOPIC,
        "--offset",
        "0",
        "--num",
        "1",
        "--format",
        "%o key=%k value-bytes=%V\n",
    ];
    let output = docker.require(&args, docker.run(true, &args, Duration::from_secs(20))?)?;
    let record = output.trim();
    if !record.starts_with("0 key=")
        || record.lines().count() != 1
        || !record
            .rsplit_once(" value-bytes=")
            .is_some_and(|(_, bytes)| bytes.parse::<u64>().is_ok())
    {
        return Err(invalid(
            "The broker did not return exactly one offset-zero WAL record",
        ));
    }
    Ok(record.into())
}

fn event_log(
    docker: &Docker,
    container: &Container,
    deadline: Instant,
    tokens: &[&str],
) -> Result<Option<String>> {
    let started = container.started()?;
    let budget = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(15));
    if budget.is_zero() {
        return Ok(None);
    }
    let logs = docker.logs(container, started, budget)?;
    Ok(fresh_log_evidence(&logs, started, tokens)?.then_some(logs))
}

fn infrastructure(docker: &Docker, evidence: &Evidence, control: bool) -> Result<()> {
    evidence.require_new(&[
        "bootstrap-intent.json",
        "metadata-initialization.log",
        "mode.json",
        "seed.json",
        "seed-intent.json",
        "ack-journal.jsonl",
        "restart-result.json",
        "restart-intent.json",
    ])?;
    if !docker.project_containers()?.is_empty()
        || !docker.project_volumes()?.is_empty()
        || docker.default_network()?.is_some()
    {
        return Err(invalid(
            "A fresh bootstrap requires empty project containers and volumes",
        ));
    }
    let session = Session {
        project: docker.project.clone(),
        daemon: docker.daemon()?,
        healthy_control: control,
    };
    evidence.save("bootstrap-intent.json", &session)?;
    docker.get(true, &["build", "wal-workload"])?;
    docker.get(true, &["up", "-d", "--wait", "etcd", "wal"])?;
    for config in ["write_caching_default", "auto_create_topics_enabled"] {
        docker.get(
            true,
            &[
                "exec", "-T", "wal", "rpk", "cluster", "config", "set", config, "false",
            ],
        )?;
    }
    if topic_present(docker)? {
        return Err(invalid(
            "The WAL topic already exists before the chosen bootstrap",
        ));
    }
    if control {
        create_topic(docker)?;
    }
    docker.get(true, &["up", "-d", "--wait", "meta"])?;
    let meta = docker.service("meta")?;
    let started = meta.started()?.to_owned();
    let deadline = Instant::now() + Duration::from_secs(90);
    let marker = if control {
        "Activated topic pool with 1 topics"
    } else {
        "Failed to notify listener: WalProvider"
    };
    while Instant::now() < deadline {
        if let Some(logs) = event_log(docker, &meta, deadline, &[marker])? {
            let current = docker.inspect(&meta.id, Some("meta"))?;
            if !current.healthy() || current.started()? != started {
                return Err(invalid("Metadata changed while proving initialization"));
            }
            evidence.write("metadata-initialization.log", logs.as_bytes())?;
            return evidence.save(
                "mode.json",
                &Bootstrap {
                    healthy_control: control,
                    at: now(),
                    meta_id: meta.id,
                    meta_started: started,
                    wal_volume: docker.volume(&format!("{}_wal", docker.project), "wal")?,
                },
            );
        }
        thread::sleep(Duration::from_secs(1));
    }
    Err(invalid(
        "Expected metadata initialization outcome not observed",
    ))
}

fn workload(docker: &Docker, verb: &str) -> Result<()> {
    docker.get(true, &["run", "--rm", "-T", "wal-workload", verb])?;
    Ok(())
}

fn seed(docker: &Docker, evidence: &Evidence, control: bool, expected: u32) -> Result<()> {
    Bootstrap::require(docker, evidence, control)?;
    evidence.require_new(&[
        "seed-intent.json",
        "seed.json",
        "before-restart.json",
        "ack-journal.jsonl",
    ])?;
    if topic_present(docker)? != control {
        return Err(invalid(
            "The WAL topic changed after metadata initialization",
        ));
    }
    evidence.save(
        "seed-intent.json",
        &json!({"expected_rows": expected, "at": now()}),
    )?;
    if !control {
        create_topic(docker)?;
    }
    docker.get(true, &["up", "-d", "--wait", "data", "front"])?;
    workload(docker, "seed")?;
    evidence.acknowledged(expected, false)?;
    let verified = Readback::verify(docker, expected)?;
    evidence.save("before-restart.json", &verified)?;
    if !verified.passed() {
        return Err(invalid(
            "The newly acknowledged fixture failed before restart",
        ));
    }
    Ok(())
}

fn restart(docker: &Docker, evidence: &Evidence, control: bool, expected: u32) -> Result<()> {
    evidence.require_new(&[
        "restart-intent.json",
        "restart-exit.json",
        "restart-started.json",
        "restart-replay.log",
        "restart-result.json",
        "readback.json",
    ])?;
    Bootstrap::require(docker, evidence, control)?;
    evidence.acknowledged(expected, false)?;
    let before: Readback = evidence.read("before-restart.json")?;
    if before.expected_rows != expected || !before.passed() {
        return Err(invalid(
            "The original pre-restart verification did not pass",
        ));
    }
    let node = docker.service("data")?;
    let initial = node.started()?.to_owned();
    let volume = node.data_volume(docker)?;
    let fresh = Readback::verify(docker, expected)?;
    if !fresh.passed() {
        return Err(invalid(
            "Fresh verification found missing or invalid ACKs before fault",
        ));
    }
    let record = offset_zero(docker)?;
    let current = docker.inspect(&node.id, Some("data"))?;
    if control != (record == NOOP)
        || !current.healthy()
        || current.started()? != initial
        || current.data_volume(docker)? != volume
    {
        return Err(invalid(
            "Datanode or offset-zero no-op no longer matches the selected fixture",
        ));
    }
    evidence.save("restart-intent.json", &json!({"container_id":node.id,"started_at":initial,"data_volume":volume,"offset_zero":record,"at":now()}))?;
    docker.get(false, &["kill", "--signal", "SIGKILL", &node.id])?;
    let killed = docker.inspect(&node.id, Some("data"))?;
    evidence.save("restart-exit.json", &killed.raw["State"])?;
    if killed.raw["State"]["Running"] != false
        || killed.raw["State"]["ExitCode"] != 137
        || killed.raw["State"]["OOMKilled"] != false
        || killed.started()? != initial
        || killed.data_volume(docker)? != volume
    {
        return Err(invalid(
            "Datanode SIGKILL on the owned volume was not proven",
        ));
    }
    docker.get(false, &["start", &node.id])?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut replay = None;
    while Instant::now() < deadline {
        let current = docker.inspect(&node.id, Some("data"))?;
        if current.healthy()
            && time(current.started()?)? > time(&initial)?
            && let Some(logs) = event_log(
                docker,
                &current,
                deadline,
                &[
                    "Replay WAL for region:",
                    "bootstrap_repro_0",
                    "rows recovered:",
                ],
            )?
        {
            replay = Some((current, logs));
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    let (recovered, logs) = replay.ok_or_else(|| {
        invalid("Fresh native WAL replay on the original datanode was not observed")
    })?;
    if recovered.data_volume(docker)? != volume {
        return Err(invalid(
            "The restarted datanode has a different mounted volume",
        ));
    }
    evidence.save("restart-started.json", &recovered.raw["State"])?;
    evidence.write("restart-replay.log", logs.as_bytes())?;
    let readback = Readback::verify(docker, expected)?;
    let after = docker.service("data")?;
    if after.id != node.id
        || !after.healthy()
        || after.started()? != recovered.started()?
        || after.data_volume(docker)? != volume
    {
        return Err(invalid(
            "Datanode identity or mount changed during post-replay readback",
        ));
    }
    let loss = readback.missing_rows > 0 && readback.wrong == 0 && readback.duplicates == 0;
    evidence.save("readback.json", &readback)?;
    evidence.save(
        "restart-result.json",
        &json!({
            "healthy_control": control, "offset_zero": record, "native_exit_code": 137,
            "readback": readback, "bug_reproduced": loss,
        }),
    )?;
    if loss {
        return Err(invalid(
            "Acknowledged data lost; see restart-result.json; failure deliberately remains nonzero",
        ));
    }
    if !readback.passed() {
        return Err(invalid(
            "Readback failed without the expected missing-row signature",
        ));
    }
    Ok(())
}

fn test(docker: &Docker, evidence: &Evidence, control: bool, expected: u32) -> Result<()> {
    evidence.acknowledged(expected, true)?;
    Session::read(docker, evidence, control)?;
    let readback = Readback::verify(docker, expected)?;
    evidence.save(&format!("verify-{}.json", now()), &readback)?;
    println!(
        "{}",
        serde_json::to_string(&readback).map_err(std::io::Error::other)?
    );
    if !readback.passed() {
        return Err(invalid("Fresh readback failed"));
    }
    Ok(())
}

fn guard(docker: &Docker, evidence: &Evidence) -> Result<()> {
    let record = offset_zero(docker)?;
    let safe = record == NOOP;
    let name = if evidence.exists("bootstrap-guard.json")? {
        format!("bootstrap-guard-{}.json", now())
    } else {
        "bootstrap-guard.json".into()
    };
    evidence.save(&name, &json!({"offset_zero": record, "safe": safe}))?;
    if !safe {
        return Err(invalid(
            "Unsafe offset-zero WAL initialization; refuse new writes",
        ));
    }
    Ok(())
}

fn shutdown(docker: &Docker, remove: bool) -> Result<()> {
    for id in docker.project_containers()? {
        docker.inspect(&id, None)?;
    }
    for name in docker.project_volumes()? {
        let role = ["data", "wal", "etcd"]
            .into_iter()
            .find(|role| name == format!("{}_{role}", docker.project))
            .ok_or_else(|| invalid(format!("Unknown project volume {name}")))?;
        docker.volume(&name, role)?;
    }
    if remove {
        if let Some(network) = docker.default_network()? {
            docker.verify_network(&network)?;
        }
        docker.get(
            true,
            &[
                "--profile",
                "tools",
                "down",
                "--volumes",
                "--remove-orphans",
            ],
        )?;
        if !docker.project_containers()?.is_empty()
            || !docker.project_volumes()?.is_empty()
            || docker.default_network()?.is_some()
        {
            return Err(invalid(
                "Owned containers, volumes or network remain after Compose teardown",
            ));
        }
        let image = format!("{}-workload:dev", docker.project);
        let args = [
            "image",
            "inspect",
            "--format",
            "{{json .Config.Labels}}",
            &image,
        ];
        let output = docker.run(false, &args, Duration::from_secs(15))?;
        if output.status.success() {
            let labels: Value = parse_json(&output.stdout)?;
            if labels["com.docker.compose.project"] != docker.project
                || labels["com.docker.compose.service"] != "wal-workload"
            {
                return Err(invalid(
                    "Refusing to remove a workload image with foreign build labels",
                ));
            }
            docker.get(false, &["image", "rm", &image])?;
        } else if !output.stderr.contains("No such image") {
            docker.require(&args, output)?;
        }
    } else {
        docker.get(true, &["stop", "front", "data", "meta"])?;
    }
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [verb] = args.as_slice() else {
        return Err(invalid("Expected one WAL controller action"));
    };
    let root = env::current_dir()?;
    let control = match env::var("CONTROL").as_deref().unwrap_or("0") {
        "0" => false,
        "1" => true,
        _ => return Err(invalid("CONTROL must be 0 or 1")),
    };
    let expected = env::var("ROWS")
        .as_deref()
        .unwrap_or("100")
        .parse::<u32>()
        .ok()
        .filter(|rows| (1..=10000).contains(rows))
        .ok_or_else(|| invalid("ROWS must be 1..10000"))?;
    let docker = Docker::new(
        &root,
        env::var("WAL_PROJECT").unwrap_or_else(|_| "greptime-wal-bootstrap".into()),
        env::var("WAL_DOCKER_HOST").unwrap_or_else(|_| "unix:///var/run/docker.sock".into()),
        expected,
    )?;
    let evidence = Evidence::open(&root)?;
    if verb == "infrastructure" {
        return infrastructure(&docker, &evidence, control);
    }
    if verb == "test" {
        return test(&docker, &evidence, control, expected);
    }
    Session::read(&docker, &evidence, control)?;
    match verb.as_str() {
        "seed" => seed(&docker, &evidence, control, expected),
        "restart" => restart(&docker, &evidence, control, expected),
        "guard" => guard(&docker, &evidence),
        "repair" => {
            let report: Value = evidence.read("restart-result.json")?;
            if report["bug_reproduced"] != true {
                return Err(invalid("Repair requires a preserved failed restart report"));
            }
            evidence.acknowledged(expected, false)?;
            evidence.require_new(&["manual-repair.json", "before-manual-repair.json"])?;
            workload(&docker, "repair")?;
            test(&docker, &evidence, control, expected)
        }
        "status" => {
            print!("{}", docker.get(true, &["ps", "--all"])?);
            Ok(())
        }
        "down" => shutdown(&docker, false),
        "docker-down" => shutdown(&docker, true),
        _ => Err(invalid(format!("Unknown WAL controller action: {verb}"))),
    }
}

fn main() -> ExitCode {
    if let Err(error) = docker::install_interrupt_handler().and_then(|()| run()) {
        eprintln!("greptime-wal-controller: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
