//! Real binary + disposable Unix HTTP endpoint; never calls Docker.
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[test]
fn child_exit_and_observer_interruption_fence_background_writers() -> std::io::Result<()> {
    for mode in [
        "exit",
        "interrupt",
        "collector-failure",
        "stalled-api",
        "explicit-endpoint",
    ] {
        let interrupt = mode == "interrupt" || mode == "stalled-api";
        let stalled_api = mode == "stalled-api";
        let explicit_endpoint = mode == "explicit-endpoint";
        let collector_failure = mode == "collector-failure";
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let socket = root.join("docker.sock");
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let ready = root.join("ready");
        let stalled = root.join("stalled");
        let server_stalled = stalled.clone();
        let forbidden = root.join("second-actor-requested");
        let server_forbidden = forbidden.clone();
        let server = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(stream) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                let mut request = [0; 4096];
                let count = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..count]);
                if stalled_api && request.contains(&"b".repeat(64)) {
                    fs::write(&server_forbidden, "unexpected request after interrupt").unwrap();
                }
                let body = if request.starts_with("GET /version ") {
                    "{\"ApiVersion\":\"1.52\"}".to_string()
                } else if request.starts_with("GET /info ") {
                    "{\"NCPU\":4}".to_string()
                } else if stalled_api && request.starts_with("GET /containers/json?") {
                    format!(
                        "[{{\"Id\":\"{}\",\"Names\":[]}},{{\"Id\":\"{}\",\"Names\":[]}}]",
                        "a".repeat(64),
                        "b".repeat(64)
                    )
                } else if stalled_api && request.contains("/stats?") {
                    fs::write(&server_stalled, "request in flight").unwrap();
                    thread::sleep(Duration::from_millis(750));
                    "{}".to_string()
                } else if stalled_api {
                    "{\"Image\":\"fixed\",\"Config\":{\"Image\":\"fixed\"},\"HostConfig\":{\"Memory\":1024,\"NanoCpus\":1},\"State\":{\"StartedAt\":\"fixed\"}}".to_string()
                } else {
                    "[]".to_string()
                };
                let status = if collector_failure && request.starts_with("GET /containers/") {
                    while !ready.exists() {
                        thread::sleep(Duration::from_millis(10));
                    }
                    "500 Internal Server Error"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let tools = root.join("tools");
        fs::create_dir(&tools)?;
        for (name, body) in [
            (
                "docker",
                format!(
                    "#!/bin/sh\necho called > docker-discovery\nprintf '%s\\n' 'unix://{}'\n",
                    socket.display()
                ),
            ),
            (
                "make",
                format!(
                    "#!/bin/sh\n[ \"$DOCKER_HOST\" = \"unix://{}\" ] && [ \"${{DOCKER_CONTEXT+x}}\" != x ] || exit 91\n(echo ready > ready; while test ! -e release; do sleep 0.05; done; echo escaped > escaped) </dev/null >/dev/null 2>&1 &\nwhile test ! -e ready; do sleep 0.01; done\n{}\n",
                    socket.display(),
                    if interrupt || collector_failure {
                        "sleep 30"
                    } else {
                        "exit 17"
                    }
                ),
            ),
        ] {
            let path = tools.join(name);
            fs::write(&path, body)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        let mut observer = Command::new(env!("CARGO_BIN_EXE_incident-resource-observer"));
        observer
            .current_dir(root)
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .env("COMPOSE_PROJECT_NAME", "synthetic-observer-only")
            .env("DOCKER_CONTEXT", "different-context-must-not-reach-child")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if explicit_endpoint {
            observer.env("DOCKER_HOST", format!("unix://{}", socket.display()));
        } else {
            observer.env_remove("DOCKER_HOST");
        }
        let mut child = observer.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("ready").exists() {
            assert!(Instant::now() < deadline, "fixture did not start");
            thread::sleep(Duration::from_millis(10));
        }
        if stalled_api {
            while !stalled.exists() {
                assert!(Instant::now() < deadline, "stalled request did not start");
                thread::sleep(Duration::from_millis(10));
            }
        }
        if interrupt {
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            assert!(Instant::now() < deadline, "observer did not exit");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status.code(),
            Some(if interrupt || collector_failure {
                1
            } else {
                17
            })
        );
        // A surviving worker may legitimately run before observer cleanup. Only
        // release the write after observer exit, so this detects an actual escape.
        let mut control = Command::new("/bin/sh")
            .args([
                "-c",
                "while test ! -e release; do sleep 0.05; done; echo control > control",
            ])
            .current_dir(root)
            .spawn()?;
        fs::write(root.join("release"), "release after observer exit")?;
        assert!(control.wait()?.success());
        assert!(root.join("control").exists());
        thread::sleep(Duration::from_millis(500));
        assert!(
            !root.join("escaped").exists(),
            "descendant escaped observer fencing: {mode}"
        );
        let records: Vec<_> = fs::read_dir(root.join("results"))?
            .filter(|entry| {
                entry.as_ref().is_ok_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("resources-")
                })
            })
            .collect();
        let failures = fs::read_dir(root.join("results"))?
            .filter(|entry| {
                entry.as_ref().is_ok_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("resource-observer-failure-")
                })
            })
            .count();
        assert_eq!(failures, usize::from(interrupt || collector_failure));
        assert_eq!(records.len(), 1);
        let text = fs::read_to_string(records[0].as_ref().unwrap().path())?;
        assert!(text.contains("\"type\":\"environment\""));
        assert!(
            !forbidden.exists(),
            "continued into second actor after interrupt"
        );
        assert_eq!(root.join("docker-discovery").exists(), !explicit_endpoint);
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
    }
    Ok(())
}
