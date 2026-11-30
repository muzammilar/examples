use std::{
    env,
    fs::File,
    io::{self, Read, Seek},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

fn read(mut file: File) -> io::Result<String> {
    file.rewind()?;
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::other("Docker output exceeds 4 MiB"));
    }
    Ok(text)
}

fn run(mut command: Command) -> io::Result<String> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let mut process = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        let limit = if started.elapsed() >= TIMEOUT {
            Some("Docker command exceeded its 120 s deadline")
        } else if stdout.metadata()?.len() > LIMIT || stderr.metadata()?.len() > LIMIT {
            Some("Docker output exceeds 4 MiB")
        } else {
            None
        };
        if let Some(message) = limit {
            let _ = process.kill();
            process.wait()?;
            return Err(io::Error::other(message));
        }
        thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(io::Error::other(format!(
            "Docker {:?} failed ({status}): {}",
            command.get_args().collect::<Vec<_>>(),
            read(stderr)?.trim()
        )));
    }
    read(stdout)
}

pub struct Docker(String);

impl Docker {
    pub fn local() -> io::Result<Self> {
        let selected = env::var("DOCKER_CONTEXT").unwrap_or_default();
        let host = match env::var("DOCKER_HOST") {
            Ok(host) if selected.is_empty() && !host.is_empty() => host,
            _ => {
                let mut command = Command::new("docker");
                command.args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ]);
                run(command)?
            }
        };
        let host = host.trim();
        if !host.strip_prefix("unix://").is_some_and(|path| {
            Path::new(path).is_absolute() && !path.chars().any(char::is_whitespace)
        }) {
            return Err(io::Error::other(
                "WAL guard requires a local Docker Unix socket",
            ));
        }
        Ok(Self(host.into()))
    }

    pub fn run(&self, args: &[&str]) -> io::Result<String> {
        let mut command = Command::new("docker");
        command.args(["--host", &self.0]).args(args);
        for name in [
            "DOCKER_CONTEXT",
            "DOCKER_HOST",
            "DOCKER_TLS",
            "DOCKER_TLS_VERIFY",
            "DOCKER_CERT_PATH",
        ] {
            command.env_remove(name);
        }
        run(command)
    }
}
