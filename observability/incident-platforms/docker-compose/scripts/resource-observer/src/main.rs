use chrono::{SecondsFormat, Utc};
use incident_resource_observer::{DockerApi, actors, environment, invalid};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod process;
use incident_resource_observer::INTERRUPTED;
use process::Workload;
extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}
fn record(log: &mut impl Write, value: Value) -> io::Result<()> {
    serde_json::to_writer(&mut *log, &value)?;
    log.write_all(b"\n")?;
    log.flush()
}
fn discover_endpoint() -> io::Result<String> {
    let mut child = Workload::new(
        Command::new("docker")
            .args([
                "context",
                "inspect",
                "--format",
                "{{(index .Endpoints \"docker\").Host}}",
            ])
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if child.exited()? {
            break;
        }
        if Instant::now() >= deadline || INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Docker context discovery interrupted or timed out",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or_else(|| invalid("Missing Docker context output"))?;
    let status = child.finish()?;
    drop(child);
    if !status.success() {
        return Err(invalid("Docker context discovery failed"));
    }
    let mut endpoint = String::new();
    use std::os::fd::AsRawFd;
    let flags = unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    stdout.take(65536).read_to_string(&mut endpoint)?;
    if endpoint.len() >= 65536 {
        return Err(invalid("Oversized Docker context output"));
    }
    Ok(endpoint)
}
fn run() -> io::Result<u8> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        unsafe {
            libc::signal(signal, interrupted as *const () as libc::sighandler_t);
        }
    }
    let endpoint = match env::var("DOCKER_HOST") {
        Ok(endpoint) => endpoint,
        Err(env::VarError::NotPresent) => discover_endpoint()?,
        Err(error) => return Err(invalid(error.to_string())),
    };
    let mut api = DockerApi::new(endpoint.trim())?;
    let project =
        env::var("COMPOSE_PROJECT_NAME").unwrap_or_else(|_| "obs-incident-platforms".into());
    let environment = environment(&mut api)?;
    let arguments: Vec<String> = env::args().skip(1).collect();
    let observe_only = arguments == ["--observe-only"];
    let command: Vec<String> = if observe_only {
        vec!["sleep".into(), "180".into()]
    } else {
        std::iter::once("make".into()).chain(arguments).collect()
    };
    fs::create_dir_all("results")?;
    let run_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(format!("results/resources-{run_id}.jsonl"))?;
    let plan = Path::new("results/plan.json");
    let fixture = if plan.exists() {
        serde_json::from_slice::<Value>(&fs::read(plan)?)?["corpus"].clone()
    } else {
        Value::Null
    };
    record(
        &mut log,
        json!({"type":"environment", "run_id":u64::try_from(run_id).map_err(io::Error::other)?, "fixture":fixture, "command":command, "environment":environment,
        "cotenancy":env::var("EXPERIMENT_COTENANCY").unwrap_or_else(|_| "Only this isolated incident-platform lab; profiles run serially; previous lab stopped with data retained.".into())}),
    )?;
    let started = Instant::now();
    let mut child = Workload::new(
        Command::new(&command[0])
            .args(&command[1..])
            .env("DOCKER_HOST", endpoint.trim())
            .env_remove("DOCKER_CONTEXT")
            .process_group(0)
            .spawn()?,
    );
    let mut seen = HashSet::new();
    let outcome = (|| {
        loop {
            if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Resource observer interrupted; evidence retained",
                ));
            }
            if child.exited()? {
                let status = child.finish()?;
                return Ok(status
                    .code()
                    .and_then(|c| u8::try_from(c).ok())
                    .unwrap_or(1));
            }
            let phase = match fs::read_to_string("results/phase") {
                Ok(value) => value.trim().to_string(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => "setup".into(),
                Err(error) => return Err(error),
            };
            let mut sample = json!({"type":"resources", "utc":chrono::DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Micros,true),"elapsed_s":started.elapsed().as_secs_f64(),"phase":phase});
            sample["actors"] = json!(actors(&mut api, &project, &mut seen)?);
            record(&mut log, sample)?;
            for _ in 0..10 {
                if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    })();
    child.finish()?;
    outcome
}
fn persist_failure(message: &str) -> io::Result<()> {
    fs::create_dir_all("results")?;
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(format!("results/resource-observer-failure-{id}.json"))?;
    record(
        &mut file,
        json!({"passed":false,"error":message,
        "scope":"Observer failed; backend effects remain ambiguous. Local process-group signal acceptance does not prove completed kernel I/O or contain processes that leave their group."}),
    )?;
    file.sync_all()
}
fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            let save_failure = persist_failure(&error.to_string());
            if let Err(failure) = save_failure {
                eprintln!("Cannot persist observer failure: {failure}");
            }
            ExitCode::FAILURE
        }
    }
}
