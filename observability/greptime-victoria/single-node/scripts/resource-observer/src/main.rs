mod docker;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use signal_hook::consts::{SIGINT, SIGTERM};
use std::{
    env,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Component, Path},
    process::{Child, Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PROJECT: &str = "obs-greptime-victoria-single";
#[derive(Clone, Copy, PartialEq)]
enum Profile {
    Comparison,
    Garage,
    ThreeSignal,
    Seaweed,
    Ceph,
}
fn three_signal_target(target: &str) -> bool {
    [
        "infrastructure",
        "driver-case",
        "resume-case",
        "projection-case",
        "test-case",
        "correctness-case",
        "collector-case",
        "retained-case",
        "remove",
        "resume-experiment-case",
        "loki-retained-case",
        "loki-window-case",
    ]
    .contains(&target)
}
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn append(file: &mut File, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}
fn unlinked(path: &Path) -> Result<()> {
    if path
        .ancestors()
        .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
    {
        return Err(invalid("Linked observer source/results ancestry").into());
    }
    Ok(())
}
fn open_control(path: &Path) -> Result<File> {
    unlinked(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("Expected regular observer input").into());
    }
    Ok(file)
}
fn control_bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_control(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("Oversized observer control file").into());
    }
    Ok(bytes)
}
fn digest(path: &Path) -> Result<String> {
    unlinked(path)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("Expected regular observer input").into());
    }
    let mut hash = Sha256::new();
    let mut file = open_control(path)?;
    let mut block = [0; 65536];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn source_pin(root: &Path, profile: Profile) -> Result<(String, String)> {
    let mut source = root.join("scripts/resource-observer");
    if profile != Profile::Comparison {
        let target = Path::new(match profile {
            Profile::Garage | Profile::Seaweed | Profile::Ceph => {
                "../../../observability/greptime-victoria/single-node/scripts/resource-observer"
            }
            Profile::ThreeSignal => {
                "../../../greptime-victoria/single-node/scripts/resource-observer"
            }
            Profile::Comparison => unreachable!(),
        });
        if fs::read_link(&source)? != target {
            return Err(invalid("Expected the tracked observer source link").into());
        }
        let repository = root
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| invalid("Missing observer checkout root"))?;
        let expected = repository.join(match profile {
            Profile::Garage | Profile::Seaweed | Profile::Ceph => {
                "observability/greptime-victoria/single-node/scripts/resource-observer"
            }
            Profile::ThreeSignal => "greptime-victoria/single-node/scripts/resource-observer",
            Profile::Comparison => unreachable!(),
        });
        unlinked(&expected)?;
        if source.canonicalize()? != expected {
            return Err(invalid("Observer source escaped the checkout").into());
        }
        source = expected;
    }
    let mut hashes = String::new();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src/main.rs",
        "src/docker.rs",
    ] {
        hashes.push_str(&digest(&source.join(name))?);
    }
    let source = format!("{:x}", Sha256::digest(hashes));
    if source != env!("OBSERVER_SOURCE_SHA256") {
        return Err(invalid("Stale resource observer; run make build-resource-observer").into());
    }
    Ok((source, digest(&env::current_exe()?)?))
}
fn allowed(target: &str) -> bool {
    [
        "infrastructure",
        "driver-case",
        "common-case",
        "retained-case",
        "native-case",
        "native-full-case",
        "remove",
        "live-case",
        "metrics-fault-case",
        "logs-fault-case",
        "witness-case",
        "batch-case",
        "query-case",
        "benchmark-case",
    ]
    .contains(&target)
}
struct Controller(Child);
impl Drop for Controller {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn stamp(meta: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}
fn captured_digest(log: &mut File, path: &Path) -> Result<String> {
    unlinked(path)?;
    let before = stamp(&log.metadata()?);
    if stamp(&fs::symlink_metadata(path)?) != before {
        return Err(invalid("Captured stream path changed").into());
    }
    log.rewind()?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    loop {
        let n = log.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    unlinked(path)?;
    if stamp(&log.metadata()?) != before || stamp(&fs::symlink_metadata(path)?) != before {
        return Err(invalid("Captured stream changed during sealing").into());
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn receipt(results: &Path, id: u64, value: &Value) -> Result<()> {
    unlinked(results)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(results.join(format!("resource-observation-{id}.json")))?;
    append(&mut file, value)?;
    file.sync_all()?;
    File::open(results)?.sync_all()?;
    Ok(())
}
fn controller_command(
    root: &Path,
    args: &[String],
    profile: Profile,
    project: &str,
    results: &Path,
) -> Result<Vec<String>> {
    let path = root
        .to_str()
        .ok_or_else(|| invalid("Example path must be UTF-8"))?;
    let mut command = vec![
        "make".into(),
        "--directory".into(),
        path.into(),
        "--file".into(),
        format!("{path}/Makefile"),
    ];
    command.extend(args.iter().cloned());
    if matches!(profile, Profile::Garage | Profile::Seaweed) {
        let relative = results
            .strip_prefix(root)?
            .to_str()
            .ok_or_else(|| invalid("Results path must be UTF-8"))?;
        // Compose's ./RESULTS_DIR mount requires a relative value. Explicit
        // assignments also override inherited MAKEFLAGS from the outer Make.
        command.push(format!("RESULTS_DIR={relative}"));
    }
    if profile != Profile::Comparison {
        command.push(format!("COMPOSE_PROJECT_NAME={project}"));
    }
    Ok(command)
}

fn observe(args: &[String]) -> Result<u8> {
    let root = env::current_dir()?.canonicalize()?;
    let profile = match args.first().map(String::as_str) {
        Some("--garage") => Profile::Garage,
        Some("--three-signal") => Profile::ThreeSignal,
        Some("--seaweedfs") => Profile::Seaweed,
        Some("--cephfs") => Profile::Ceph,
        _ => Profile::Comparison,
    };
    let (project, results, args) = if matches!(profile, Profile::Garage | Profile::Seaweed) {
        if args.len() < 6 || args[4] != "--" || Path::new(&args[1]) != root {
            let option = if profile == Profile::Garage {
                "--garage"
            } else {
                "--seaweedfs"
            };
            return Err(
                invalid(format!("Expected {option} ROOT PROJECT RESULTS -- TARGET")).into(),
            );
        }
        let project = &args[2];
        if project.is_empty()
            || !project
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            || !project.as_bytes()[0].is_ascii_alphanumeric()
        {
            return Err(invalid("Unexpected observer project").into());
        }
        let results = root.join(&args[3]);
        if !results.starts_with(root.join("results"))
            || results
                .components()
                .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
        {
            return Err(invalid("Storage observations must remain in owned results").into());
        }
        (project.as_str(), results, &args[5..])
    } else if profile == Profile::Ceph {
        if args.len() < 4 || args[2] != "--" || Path::new(&args[1]) != root {
            return Err(invalid("Expected --cephfs ROOT -- TARGET").into());
        }
        ("ceph-filesystem-ha", root.join("results"), &args[3..])
    } else if profile == Profile::ThreeSignal {
        if args.len() < 4 || args[2] != "--" || Path::new(&args[1]) != root {
            return Err(invalid("Expected --three-signal ROOT -- TARGET").into());
        }
        (
            "obs-three-signal-incident",
            root.join("results"),
            &args[3..],
        )
    } else {
        (PROJECT, root.join("results"), args)
    };
    unlinked(&root)?;
    let controller = if profile == Profile::Ceph {
        "scripts/guard.py"
    } else {
        "scripts/control.py"
    };
    for name in ["Makefile", controller] {
        unlinked(&root.join(name))?;
        if !fs::symlink_metadata(root.join(name))?.is_file() {
            return Err(invalid("Run observer from this example checkout").into());
        }
    }
    let pin = source_pin(&root, profile)?;
    if env::var("COMPOSE_PROJECT_NAME").is_ok_and(|v| v != project) {
        return Err(invalid("Unexpected observer project").into());
    }
    let only = args == ["--observe-only"];
    if !only
        && (args.is_empty()
            || !(if profile == Profile::Ceph {
                [
                    "build-guests",
                    "docker-up",
                    "build-workload",
                    "up",
                    "test",
                    "verify",
                    "failover",
                    "test-production",
                    "guest-failure",
                    "disk-failure",
                    "backup",
                    "restore",
                    "kernel-up",
                    "kernel-test",
                    "kernel-verify",
                    "kernel-reopen",
                    "kernel-compare",
                    "kernel-mds-failure",
                    "kernel-test-production",
                    "resources",
                    "recover-keyrings",
                    "down",
                    "docker-down",
                    "build-kernel",
                    "status",
                ]
                .contains(&args[0].as_str())
            } else if profile == Profile::Seaweed {
                [
                    "docker-up",
                    "build",
                    "up",
                    "test",
                    "verify",
                    "repair",
                    "failover",
                    "disk-failure",
                    "metadata-failure",
                    "control-failure",
                    "filer-failure",
                    "gateway-failure",
                    "cold-reopen",
                    "multipart-failure",
                    "replica-test",
                    "benchmark",
                    "status",
                    "down",
                    "docker-down",
                ]
                .contains(&args[0].as_str())
            } else if profile == Profile::Garage {
                [
                    "config",
                    "docker-up",
                    "up",
                    "test",
                    "verify",
                    "repair",
                    "failover",
                    "disk-failure",
                    "gateway-failure",
                    "multipart-failure",
                    "cold-reopen",
                    "benchmark",
                    "status",
                    "down",
                    "docker-down",
                ]
                .contains(&args[0].as_str())
            } else if profile == Profile::ThreeSignal {
                three_signal_target(&args[0])
            } else {
                allowed(&args[0])
            })
            || args[1..]
                .iter()
                .any(|v| !v.starts_with("PYTHON=") || v.len() == 7 || v.contains(['\n', '\0'])))
    {
        return Err(
            invalid("Expected an owned observed Make target and optional PYTHON=...").into(),
        );
    }
    unlinked(&results)?;
    match fs::symlink_metadata(&results) {
        Ok(m) if m.is_dir() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir_all(&results)?,
        Ok(_) => return Err(invalid("Results must be a real owned directory").into()),
        Err(e) => return Err(e.into()),
    }
    let endpoint = docker::endpoint()?;
    let mut docker = docker::Docker::new(&endpoint, project, profile != Profile::Comparison)?;
    let environment = docker.environment()?;
    docker.preflight(&root)?;
    let id = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let started = Instant::now();
    let command = if only {
        vec![
            "comparison-resource-observer".into(),
            "--observe-only".into(),
        ]
    } else {
        controller_command(&root, args, profile, project, &results)?
    };
    let relative_results = results.strip_prefix(&root)?;
    let plan = results.join("plan.json");
    unlinked(&plan)?;
    let fixture = if plan.exists() {
        serde_json::from_slice::<Value>(&control_bytes(&plan, 1024 * 1024)?)?["corpus"].clone()
    } else {
        Value::Null
    };
    let stream_path = results.join(format!("resources-{id}.jsonl"));
    let mut log = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&stream_path)?;
    let observer = if profile != Profile::Comparison {
        json!({"source_sha256":pin.0,"binary_sha256":pin.1,"docker_endpoint":endpoint,"project":project,"root":root,"epoch_keys":true})
    } else {
        json!({"source_sha256":pin.0,"binary_sha256":pin.1,"docker_endpoint":endpoint})
    };
    append(
        &mut log,
        &json!({"type":"environment","run_id":id,"fixture":fixture,"command":command,"environment":environment,"observer":observer,"cotenancy":env::var("COMPARISON_COTENANCY").unwrap_or_else(|_|"Only example roles are sampled; host/other-lab co-tenancy was not measured.".into())}),
    )?;
    log.sync_all()?;
    File::open(&results)?.sync_all()?;
    let interrupted = Arc::new(AtomicUsize::new(0));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register_usize(signal, interrupted.clone(), signal as usize)?;
    }
    let mut controller = if only {
        None
    } else {
        Some(Controller(
            Command::new(&command[0])
                .args(&command[1..])
                .env("DOCKER_HOST", &endpoint)
                .env("COMPOSE_PROJECT_NAME", project)
                .env_remove("DOCKER_CONTEXT")
                .env_remove("DOCKER_TLS")
                .env_remove("DOCKER_TLS_VERIFY")
                .env_remove("DOCKER_CERT_PATH")
                .envs(if matches!(profile, Profile::Garage | Profile::Seaweed) {
                    vec![("RESULTS_DIR", relative_results.as_os_str())]
                } else {
                    Vec::new()
                })
                .process_group(0)
                .spawn()?,
        ))
    };
    let mut capture_error: Option<String> = None;
    loop {
        let signal = interrupted.load(Ordering::Relaxed);
        let status = if let Some(child) = &mut controller {
            child
                .0
                .try_wait()?
                .map(|v| v.code().unwrap_or_else(|| 128 + v.signal().unwrap_or(1)) as u8)
        } else {
            (started.elapsed() >= Duration::from_secs(180)
                || signal != 0
                || capture_error.is_some())
            .then_some(0)
        };
        if let Some(code) = status {
            if let Err(e) = log.sync_all() {
                capture_error = Some(e.to_string());
            }
            match source_pin(&root, profile) {
                Ok(current) if current == pin => {}
                Ok(_) => {
                    capture_error = Some("Observer source/binary changed during collection".into())
                }
                Err(error) => capture_error = Some(error.to_string()),
            }
            let stream_sha = match captured_digest(&mut log, &stream_path) {
                Ok(sha) => Some(sha),
                Err(error) => {
                    capture_error = Some(error.to_string());
                    None
                }
            };
            receipt(
                &results,
                id,
                &json!({"run_id":id,"observer":observer,"stream_sha256":stream_sha,"complete":code==0&&signal==0&&capture_error.is_none(),"controller_exit_code":code,"interrupted_by":(signal!=0).then_some(signal),"collector_error":capture_error}),
            )?;
            return Ok(if signal != 0 {
                128 + signal as u8
            } else if capture_error.is_some() {
                code.max(1)
            } else {
                code
            });
        }
        // A fault controller owns its recovery. On capture failure/interrupt,
        // stop sampling and let that foreground controller drain, then fail Make.
        if signal == 0 && capture_error.is_none() {
            let result: Result<()> = (|| {
                let phase = results.join("phase");
                unlinked(&phase)?;
                let phase = if phase.exists() {
                    String::from_utf8(control_bytes(&phase, 4096)?)?
                        .trim()
                        .to_owned()
                } else {
                    "setup".into()
                };
                let utc = DateTime::<Utc>::from(SystemTime::now()).to_rfc3339();
                let elapsed = started.elapsed().as_secs_f64();
                let actors = docker.sample(&root)?;
                if interrupted.load(Ordering::Relaxed) == 0 {
                    append(
                        &mut log,
                        &json!({"type":"resources","utc":utc,"elapsed_s":elapsed,"phase":phase,"actors":actors}),
                    )?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("Resource capture failed; draining controller: {error}");
                capture_error = Some(error.to_string());
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}
fn project(input: &Value) -> Result<Value> {
    if !input.is_object() || !input["value"].is_object() {
        return Err(invalid("Projection input must be an object").into());
    }
    match input["mode"].as_str() {
        Some("configuration") => docker::configuration(&input["value"]),
        Some("counters") => Ok(docker::counters(&input["value"])),
        Some("environment") => Ok(docker::environment(&input["version"], &input["value"])),
        _ => Err(invalid("Unknown projection").into()),
    }
}
fn run() -> Result<u8> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args == ["--source-sha256"] {
        println!("{}", env!("OBSERVER_SOURCE_SHA256"));
        io::stdout().flush()?;
        return Ok(0);
    }
    if args == ["--project-legacy"] {
        let mut raw = Vec::new();
        io::stdin()
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > 16 * 1024 * 1024 {
            return Err(invalid("Projection request exceeds 16 MiB").into());
        }
        let input: Value = serde_json::from_slice(&raw)?;
        let out = if let Some(rows) = input.as_array() {
            Value::Array(rows.iter().map(project).collect::<Result<Vec<_>>>()?)
        } else {
            project(&input)?
        };
        serde_json::to_writer(io::stdout().lock(), &out)?;
        io::stdout().flush()?;
        return Ok(0);
    }
    observe(&args)
}
fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("comparison-resource-observer: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn ceph_fixed_results_and_project_preserve_kernel_target() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let command = controller_command(
            root,
            &["kernel-compare".into()],
            Profile::Ceph,
            "ceph-filesystem-ha",
            &root.join("results"),
        )
        .unwrap();
        assert_eq!(
            &command[5..],
            &["kernel-compare", "COMPOSE_PROJECT_NAME=ceph-filesystem-ha"]
        );
    }
    #[test]
    fn seaweed_compose_uses_relative_results_and_explicit_project() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let command = controller_command(
            root,
            &["verify".into()],
            Profile::Seaweed,
            "seaweedfs-custom",
            &root.join("results/retained"),
        )
        .unwrap();
        assert!(command.contains(&"RESULTS_DIR=results/retained".into()));
        assert!(command.contains(&"COMPOSE_PROJECT_NAME=seaweedfs-custom".into()));
    }
    #[test]
    fn garage_make_receives_relative_results_even_with_inherited_absolute_override() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(
            root.join("Makefile"),
            "verify:\n\t@printf '%s\\n' './$(RESULTS_DIR):/results' '$(COMPOSE_PROJECT_NAME)'\n",
        )
        .unwrap();
        let absolute = root.join("results/recovery");
        let command = controller_command(
            &root,
            &["verify".into()],
            Profile::Garage,
            "garage-custom",
            &absolute,
        )
        .unwrap();
        assert!(command.contains(&"RESULTS_DIR=results/recovery".into()));
        let output = Command::new("/usr/bin/make")
            .args(&command[1..])
            .env(
                "MAKEFLAGS",
                " -- RESULTS_DIR=/foreign/absolute COMPOSE_PROJECT_NAME=foreign",
            )
            .env("RESULTS_DIR", &absolute)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("./results/recovery:/results\ngarage-custom\n"),
            "{text}"
        );
        assert!(!text.contains(".//foreign"));
    }

    #[test]
    fn gv_default_keeps_its_original_make_arguments() {
        let command = controller_command(
            Path::new("/owned/example"),
            &["benchmark-case".into(), "PYTHON=python3".into()],
            Profile::Comparison,
            PROJECT,
            Path::new("/owned/example/results"),
        )
        .unwrap();
        assert_eq!(
            command,
            [
                "make",
                "--directory",
                "/owned/example",
                "--file",
                "/owned/example/Makefile",
                "benchmark-case",
                "PYTHON=python3"
            ]
        );
    }
}

#[cfg(test)]
mod three_signal_tests {
    use super::*;
    #[test]
    fn three_signal_command_pins_project_and_only_its_targets() {
        let root = Path::new("/owned/three-signal");
        let command = controller_command(
            root,
            &["test-case".into(), "PYTHON=python3".into()],
            Profile::ThreeSignal,
            "obs-three-signal-incident",
            &root.join("results"),
        )
        .unwrap();
        assert_eq!(
            command.last().unwrap(),
            "COMPOSE_PROJECT_NAME=obs-three-signal-incident"
        );
        assert!(!command.iter().any(|v| v.starts_with("RESULTS_DIR=")));
        for target in [
            "infrastructure",
            "driver-case",
            "resume-case",
            "projection-case",
            "test-case",
            "correctness-case",
            "collector-case",
            "retained-case",
            "remove",
            "resume-experiment-case",
            "loki-retained-case",
            "loki-window-case",
        ] {
            assert!(three_signal_target(target));
        }
        for target in ["test", "docker-down", "verify", "native-case", "up"] {
            assert!(!three_signal_target(target));
        }
    }
}
