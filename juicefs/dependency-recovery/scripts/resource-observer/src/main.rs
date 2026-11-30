mod docker;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use signal_hook::consts::{SIGINT, SIGTERM};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, BufWriter, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PROJECT: &str = "juicefs-dependency-recovery";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn append(log: &mut impl Write, event: &Value) -> Result<()> {
    serde_json::to_writer(&mut *log, event)?;
    log.write_all(b"\n")?;
    log.flush()?;
    Ok(())
}

fn action_allowed(action: &str) -> bool {
    matches!(
        action,
        "docker-up"
            | "up"
            | "test"
            | "verify"
            | "backup"
            | "locks"
            | "metadata-outage"
            | "object-store-outage"
            | "down"
            | "docker-down"
    )
}

fn observe() -> Result<u8> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [python, action] = args.as_slice() else {
        return Err(invalid("usage: juicefs-resource-observer PYTHON ACTION").into());
    };
    let action = action
        .to_str()
        .filter(|action| action_allowed(action))
        .ok_or_else(|| invalid("unknown JuiceFS observation action"))?;
    if !fs::symlink_metadata("scripts").is_ok_and(|metadata| metadata.is_dir())
        || !fs::symlink_metadata("scripts/control.py").is_ok_and(|metadata| metadata.is_file())
    {
        return Err(invalid("run this observer from its JuiceFS example directory").into());
    }
    let root = Path::new("results");
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(root)?,
        Ok(_) => return Err(invalid("results must be an example-owned directory").into()),
        Err(error) => return Err(error.into()),
    }
    let endpoint = docker::local_endpoint()?;
    let mut docker = docker::Docker::connect(&endpoint)?;
    let environment = docker.environment()?;

    let run_id = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let started = Instant::now();
    let directory = root.join(format!("{action}-{run_id}"));
    fs::create_dir(&directory)?;
    let command = [
        python
            .to_str()
            .ok_or_else(|| invalid("Python command must be UTF-8"))?,
        "scripts/control.py",
        action,
    ];
    let mut log = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(format!("resources-{run_id}.jsonl")))?,
    );
    append(
        &mut log,
        &json!({
            "type":"environment", "run_id":run_id, "command":command, "environment":environment,
            "cotenancy":env::var("JUICEFS_COTENANCY").unwrap_or_else(|_| "Only JuiceFS example roles are sampled; host co-tenancy was not measured.".into()),
        }),
    )?;

    let interrupted = Arc::new(AtomicUsize::new(0));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register_usize(signal, interrupted.clone(), signal as usize)?;
    }
    let mut child = Command::new(python)
        .args(&command[1..])
        .env("DOCKER_HOST", endpoint)
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_TLS")
        .env_remove("DOCKER_TLS_VERIFY")
        .env_remove("DOCKER_CERT_PATH")
        .env("JUICEFS_PHASE_DIR", directory.canonicalize()?)
        // A terminal Ctrl-C must not interrupt the controller during fault recovery.
        .process_group(0)
        .spawn()?;
    let mut capture_error = None;
    loop {
        let signal = interrupted.load(Ordering::Relaxed);
        if let Some(status) = child.try_wait()? {
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8;
            if signal == 0 && capture_error.is_none() {
                return Ok(code);
            }
            let receipt = json!({"complete": false, "interrupted_by": (signal != 0).then_some(signal),
                                 "error": capture_error, "controller_exit_code": code});
            let output = directory.join("resource-observation.json");
            if let Err(error) = fs::write(output, receipt.to_string() + "\n") {
                eprintln!("Cannot preserve observer failure receipt: {error}");
            }
            return Ok(if signal != 0 {
                128 + signal as u8
            } else {
                code.max(1)
            });
        }
        // Drain an active controller after an interrupt or capture failure so its
        // own bounded recovery and cleanup can finish. Make will stop on our status.
        if signal == 0 && capture_error.is_none() {
            let utc = DateTime::<Utc>::from(SystemTime::now()).to_rfc3339();
            let elapsed = started.elapsed().as_secs_f64();
            let sample = docker.sample(&interrupted).and_then(|actors| {
                if interrupted.load(Ordering::Relaxed) == 0 {
                    append(&mut log, &json!({"type":"resources", "utc":utc, "elapsed_s":elapsed, "actors":actors}))?;
                }
                Ok(())
            });
            if let Err(error) = sample {
                eprintln!("Resource capture failed; waiting for the active controller: {error}");
                capture_error = Some(error.to_string());
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn main() -> ExitCode {
    match observe() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("juicefs-resource-observer: {error}");
            ExitCode::FAILURE
        }
    }
}
