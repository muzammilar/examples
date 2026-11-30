//! ClickStack metadata-first bootstrap. Kubernetes ownership is checked by the host launcher.
use crate::invalid;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const SCRIPT: &str = r#"
const [url,method,body,cookie,token]=process.argv.slice(1);
const headers={'Content-Type':'application/json'};
if(cookie)headers.Cookie=cookie;
if(token)headers.Authorization=token;
const response=await fetch(url,{method,headers,body:body==='null'?undefined:body,redirect:'manual',signal:AbortSignal.timeout(5000)});
const decoder=new TextDecoder();
let text='',bytes=0;
const reader=response.body?.getReader();
if(reader){
  try{
    while(true){
      const {done,value}=await reader.read();
      if(done)break;
      bytes+=value.byteLength;
      if(bytes>1048576){await reader.cancel();throw Error('Oversized native API response');}
      text+=decoder.decode(value,{stream:true});
    }
    text+=decoder.decode();
  }finally{reader.releaseLock();}
}
console.log(JSON.stringify({status:response.status,body:text,cookies:response.headers.getSetCookie()}));
"#;
const SCOPE: &str =
    "App/Mongo/source defaults and empty ingress probes; workload correctness is separate";
const CAP: u64 = 4 * 1024 * 1024;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

trait Transport {
    fn kube(&mut self, args: &[String], timeout: Duration) -> io::Result<Value>;
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()>;
    fn elapsed(&self) -> Duration;
    fn pause(&mut self);
}
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).to_owned()).collect()
}
fn request(
    t: &mut impl Transport,
    pod: &str,
    endpoint: &str,
    body: Value,
    cookie: &str,
    token: &str,
) -> io::Result<Value> {
    let url = match endpoint {
        "/ready" | "/installation" | "/login/password" | "/register/password" | "/team"
        | "/connections" | "/sources" => format!("http://127.0.0.1:8000{endpoint}"),
        "/collector-health" => "http://clickstack-collector:13133/".into(),
        "/collector-logs" => "http://clickstack-collector:4318/v1/logs".into(),
        _ => return Err(invalid("Unexpected ClickStack endpoint")),
    };
    let mut command = args(&[
        "exec",
        pod,
        "--container",
        "app",
        "--",
        "node",
        "--input-type=module",
        "-e",
        SCRIPT,
    ]);
    command.extend([
        url,
        if body.is_null() { "GET" } else { "POST" }.into(),
        body.to_string(),
        cookie.into(),
        token.into(),
    ]);
    let value = t.kube(&command, Duration::from_secs(20))?;
    if !value["status"]
        .as_u64()
        .is_some_and(|s| (100..=599).contains(&s))
        || !value["body"].is_string()
        || !value["cookies"]
            .as_array()
            .is_some_and(|cookies| cookies.iter().all(Value::is_string))
    {
        return Err(invalid("Malformed native API response"));
    }
    Ok(value)
}
fn bootstrap(t: &mut impl Transport) -> io::Result<()> {
    t.kube(
        &args(&[
            "rollout",
            "status",
            "deployment/clickstack-app",
            "--timeout=180s",
        ]),
        Duration::from_secs(190),
    )?;
    let pods = t.kube(
        &args(&[
            "get",
            "pods",
            "--selector",
            "app.kubernetes.io/instance=clickstack,app=clickstack",
            "-o",
            "json",
        ]),
        Duration::from_secs(20),
    )?;
    let pods: Vec<_> = pods["items"]
        .as_array()
        .ok_or_else(|| invalid("Expected Kubernetes Pod list"))?
        .iter()
        .filter(|p| p["metadata"]["deletionTimestamp"].is_null())
        .collect();
    if pods.len() != 1 {
        return Err(invalid("Expected exactly one owned native application Pod"));
    }
    let pod = pods[0]["metadata"]["name"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .ok_or_else(|| invalid("Invalid application Pod name"))?;
    let ready = request(t, pod, "/ready", Value::Null, "", "")?;
    t.save("ready.json", &ready)?;
    if ready["status"] != 200 {
        return Err(invalid("Native application is not ready"));
    }
    let installation = request(t, pod, "/installation", Value::Null, "", "")?;
    t.save("installation-before.json", &installation)?;
    let body: Value =
        serde_json::from_str(installation["body"].as_str().unwrap()).map_err(io::Error::other)?;
    let exists = body["isTeamExisting"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid native installation state"))?;
    let mut credentials =
        json!({"email":"incident@example.test","password":"Local-Incident-P4ssword!"});
    if !exists {
        credentials["confirmPassword"] = credentials["password"].clone();
    }
    let auth = request(
        t,
        pod,
        if exists {
            "/login/password"
        } else {
            "/register/password"
        },
        credentials,
        "",
        "",
    )?;
    t.save("native-auth.json", &auth)?;
    let cookies = auth["cookies"].as_array().unwrap();
    if !matches!(auth["status"].as_u64(), Some(200 | 302 | 303)) || cookies.is_empty() {
        return Err(invalid("Native metadata login/registration failed"));
    }
    let cookie = cookies
        .iter()
        .map(|c| c.as_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    for endpoint in ["/team", "/connections", "/sources"] {
        let value = request(t, pod, endpoint, Value::Null, &cookie, "")?;
        t.save(&format!("{}.json", &endpoint[1..]), &value)?;
        if value["status"] != 200 {
            return Err(invalid(format!("Native metadata API failed: {endpoint}")));
        }
    }
    let started = t.elapsed();
    loop {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(invalid("Bootstrap interrupted"));
        }
        if t.elapsed().saturating_sub(started) >= Duration::from_secs(90) {
            return Err(invalid("Native collector did not become ready"));
        }
        match request(t, pod, "/collector-health", Value::Null, "", "") {
            Ok(value) => {
                t.save("collector-health.json", &value)?;
                if value["status"] == 200 {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error),
        }
        t.pause();
    }
    let unauthorized = request(t, pod, "/collector-logs", json!({}), "", "")?;
    let authorized = request(
        t,
        pod,
        "/collector-logs",
        json!({}),
        "",
        "local-incident-ingestion-token-only",
    )?;
    t.save(
        "ingress-auth.json",
        &json!({"unauthorized":unauthorized,"authorized":authorized}),
    )?;
    if !matches!(unauthorized["status"].as_u64(), Some(401 | 403)) || authorized["status"] != 200 {
        return Err(invalid("Native ingress authentication contract failed"));
    }
    Ok(())
}

struct ActiveChild(Child);
impl Drop for ActiveChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            // Every subprocess owns a process group; fence descendants before reap.
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
}
fn regular(path: &Path) -> io::Result<Vec<u8>> {
    for component in path.ancestors() {
        if fs::symlink_metadata(component)?.file_type().is_symlink() {
            return Err(invalid("Linked bootstrap path"));
        }
    }
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("Expected regular bootstrap file"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(CAP + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CAP {
        return Err(invalid("Oversized bootstrap file"));
    }
    Ok(bytes)
}
fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}
struct PrivateConfig(PathBuf);
impl Drop for PrivateConfig {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
struct Kubernetes {
    binary: PathBuf,
    root: PathBuf,
    destination: PathBuf,
    config_sha: Vec<u8>,
    started: Instant,
    sequence: usize,
}
impl Transport for Kubernetes {
    fn kube(&mut self, args: &[String], timeout: Duration) -> io::Result<Value> {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(invalid("Bootstrap interrupted"));
        }
        let config = self.root.join("results/kubeconfig");
        if Sha256::digest(regular(&config)?).as_slice() != self.config_sha {
            return Err(invalid("Private kubeconfig changed during bootstrap"));
        }
        self.sequence += 1;
        let prefix = format!("command-{:03}", self.sequence);
        let stdout = self.destination.join(format!("{prefix}.stdout"));
        let stderr = self.destination.join(format!("{prefix}.stderr"));
        let sealed_config = self.destination.join("kubeconfig");
        if Sha256::digest(regular(&sealed_config)?).as_slice() != self.config_sha {
            return Err(invalid("Sealed kubeconfig changed during bootstrap"));
        }
        let cache = self.destination.join("cache");
        let mut child = ActiveChild(
            Command::new(&self.binary)
                .args([
                    "--kubeconfig",
                    sealed_config
                        .to_str()
                        .ok_or_else(|| invalid("Invalid kubeconfig path"))?,
                    "--context",
                    "kind-clickstack-incident",
                    "--namespace",
                    "incident-lab",
                    "--cache-dir",
                    cache
                        .to_str()
                        .ok_or_else(|| invalid("Invalid bootstrap cache path"))?,
                ])
                .args(args)
                .current_dir(&self.root)
                .env_clear()
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(create(&stdout)?)
                .stderr(create(&stderr)?)
                .spawn()?,
        );
        let start = Instant::now();
        let status = loop {
            if INTERRUPTED.load(Ordering::Relaxed) {
                return Err(invalid("Bootstrap interrupted"));
            }
            if fs::metadata(&stdout)?.len() > CAP || fs::metadata(&stderr)?.len() > CAP {
                return Err(invalid("Oversized bootstrap command output"));
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Bootstrap command deadline exceeded",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        };
        File::open(&stdout)?.sync_all()?;
        File::open(&stderr)?.sync_all()?;
        if !status.success() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("Bootstrap kubectl failed; inspect {prefix}.stderr"),
            ));
        }
        let output = regular(&stdout)?;
        if args.first().is_some_and(|a| a == "rollout") {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&output).map_err(|error| invalid(error.to_string()))
    }
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
        let path = self.destination.join(name);
        let next = path.with_extension("json.next");
        let mut file = create(&next)?;
        serde_json::to_writer_pretty(&mut file, value).map_err(io::Error::other)?;
        writeln!(file)?;
        file.sync_all()?;
        fs::rename(next, path)?;
        File::open(&self.destination)?.sync_all()
    }
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    fn pause(&mut self) {
        thread::sleep(Duration::from_secs(1));
    }
}
pub fn run(root: &Path, request: &Value) -> io::Result<Value> {
    if root.file_name().and_then(|s| s.to_str()) != Some("clickstack")
        || root.canonicalize()? != root
    {
        return Err(invalid("Expected owned ClickStack working directory"));
    }
    let config: Value = serde_json::from_slice(&regular(&root.join("deploy/lab.json"))?)
        .map_err(io::Error::other)?;
    if config["system"] != "clickstack"
        || config["cluster"] != "clickstack-incident"
        || config["namespace"] != "incident-lab"
    {
        return Err(invalid("Unexpected ClickStack deployment identity"));
    }
    let attempt = request["attempt"]
        .as_str()
        .filter(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .ok_or_else(|| invalid("Invalid bootstrap attempt ID"))?;
    let binary = PathBuf::from(
        request["kubectl"]
            .as_str()
            .ok_or_else(|| invalid("Missing kubectl executable"))?,
    );
    if !binary.is_absolute() || !fs::metadata(&binary)?.is_file() {
        return Err(invalid("Expected installed kubectl executable"));
    }
    let config_bytes = regular(&root.join("results/kubeconfig"))?;
    let config_digest = Sha256::digest(&config_bytes);
    let config_sha = config_digest.to_vec();
    if request["kubeconfig_sha256"] != format!("{config_digest:x}") {
        return Err(invalid(
            "Private kubeconfig differs from ownership validation",
        ));
    }
    let parent = root.join("results/bootstrap");
    match fs::symlink_metadata(&parent) {
        Ok(meta) if meta.is_dir() => (),
        Ok(_) => return Err(invalid("Linked bootstrap evidence directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&parent)?,
        Err(error) => return Err(error),
    }
    if parent.canonicalize()? != parent {
        return Err(invalid("Linked bootstrap evidence directory"));
    }
    let destination = parent.join(attempt);
    fs::create_dir(&destination)?;
    // Attempts are private and fresh; all old incomplete/failed attempts remain untouched.
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o700))?;
    unsafe {
        libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, interrupt as *const () as libc::sighandler_t);
    }
    let private_path = destination.join("kubeconfig");
    let mut sealed = create(&private_path)?;
    let private_config = PrivateConfig(private_path);
    sealed.write_all(&config_bytes)?;
    sealed.sync_all()?;
    drop(sealed);
    fs::create_dir(destination.join("cache"))?;
    let mut transport = Kubernetes {
        binary,
        root: root.into(),
        destination: destination.clone(),
        config_sha,
        started: Instant::now(),
        sequence: 0,
    };
    transport.save("tooling.json", &json!({
        "compiled_source_sha256":env!("REPORT_SOURCE_SHA256"),
        "kubeconfig_sha256":format!("{config_digest:x}"),
        "host_adapter_sha256":format!("{:x}",Sha256::digest(regular(&root.join("scripts/bootstrap.py"))?)),
    }))?;
    let outcome = bootstrap(&mut transport);
    let cleanup =
        fs::remove_file(&private_config.0).and_then(|()| File::open(&destination)?.sync_all());
    let outcome = match (outcome, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(invalid(format!(
            "Private kubeconfig cleanup failed: {error}"
        ))),
        (Err(error), Err(cleanup)) => Err(invalid(format!(
            "{error}; private kubeconfig cleanup failed: {cleanup}"
        ))),
    };
    if let Err(error) = outcome {
        let failure =
            json!({"native_bootstrap_passed":false,"error":error.to_string(),"scope":SCOPE});
        if let Err(save_error) = transport.save("failure.json", &failure) {
            return Err(invalid(format!("{error}; failure receipt: {save_error}")));
        }
        return Err(error);
    }
    transport.save(
        "status.json",
        &json!({"native_bootstrap_passed":true,"scope":SCOPE}),
    )?;
    Ok(json!({"attempt":attempt,"native_bootstrap_passed":true}))
}

/// Offline replay of retained HTTP envelopes; Pod discovery and time are projections.
pub fn replay(request: &Value) -> io::Result<Value> {
    struct Saved {
        responses: Value,
        published: serde_json::Map<String, Value>,
        tick: std::cell::Cell<u64>,
    }
    impl Transport for Saved {
        fn kube(&mut self, argv: &[String], _: Duration) -> io::Result<Value> {
            match argv[0].as_str() {
                "rollout" => Ok(Value::Null),
                "get" => Ok(json!({"items":[{"metadata":{"name":"clickstack-app-fixture"}}]})),
                "exec" => {
                    let url = argv[9].as_str();
                    let key = match url {
                        "http://127.0.0.1:8000/installation" => "installation-before",
                        "http://127.0.0.1:8000/login/password"
                        | "http://127.0.0.1:8000/register/password" => "native-auth",
                        "http://clickstack-collector:13133/" => "collector-health",
                        "http://clickstack-collector:4318/v1/logs" => {
                            let auth = if argv[13].is_empty() {
                                "unauthorized"
                            } else {
                                "authorized"
                            };
                            return self
                                .responses
                                .get("ingress-auth")
                                .and_then(|v| v.get(auth))
                                .cloned()
                                .ok_or_else(|| invalid("Unavailable archived ingress response"));
                        }
                        _ => url
                            .strip_prefix("http://127.0.0.1:8000/")
                            .ok_or_else(|| invalid("Invalid replay endpoint"))?,
                    };
                    self.responses.get(key).cloned().ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "Unavailable archived collector response",
                        )
                    })
                }
                _ => Err(invalid("Unexpected replay command")),
            }
        }
        fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
            self.published.insert(name.into(), value.clone());
            Ok(())
        }
        fn elapsed(&self) -> Duration {
            let now = self.tick.get();
            self.tick.set(now + 45);
            Duration::from_secs(now)
        }
        fn pause(&mut self) {}
    }
    let mut saved = Saved {
        responses: request["responses"].clone(),
        published: Default::default(),
        tick: Default::default(),
    };
    let outcome = match bootstrap(&mut saved) {
        Ok(()) => {
            saved.save(
                "status.json",
                &json!({"native_bootstrap_passed":true,"scope":SCOPE}),
            )?;
            json!({"passed":true})
        }
        Err(error) => {
            json!({"passed":false,"error":error.to_string(),"type":if error.to_string()=="Native collector did not become ready" {"TimeoutError"} else {"RuntimeError"}})
        }
    };
    Ok(json!({"published":saved.published,"outcome":outcome}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn stalled_command_is_fenced_and_reaped_with_raw_logs_retained() {
        let directory = tempfile::tempdir().unwrap();
        let canonical = directory.path().canonicalize().unwrap();
        let root = canonical.as_path();
        fs::create_dir(root.join("results")).unwrap();
        fs::write(root.join("results/kubeconfig"), b"private").unwrap();
        fs::write(root.join("kubeconfig"), b"private").unwrap();
        let binary = root.join("fake-kubectl");
        let marker = root.join("orphan-marker");
        let script = format!(
            "#!/bin/sh\n/bin/sh -c 'sleep 1; echo alive > \"$1\"' child '{}' &\nwait\n",
            marker.display()
        );
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mut transport = Kubernetes {
            binary,
            root: root.into(),
            destination: root.into(),
            config_sha: Sha256::digest(b"private").to_vec(),
            started: Instant::now(),
            sequence: 0,
        };
        let started = Instant::now();
        let error = transport
            .kube(&args(&["get", "pods"]), Duration::from_millis(75))
            .unwrap_err();
        assert!(error.to_string().contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(root.join("command-001.stdout").is_file());
        assert!(root.join("command-001.stderr").is_file());
        thread::sleep(Duration::from_millis(1100));
        assert!(
            !marker.exists(),
            "subprocess descendant survived its process group fence"
        );
        assert!(Command::new(&transport.binary).status().unwrap().success());
        assert!(
            marker.exists(),
            "unfenced control must execute the descendant payload"
        );
    }

    #[test]
    fn replaced_private_config_refuses_before_any_subprocess() {
        let directory = tempfile::tempdir().unwrap();
        let canonical = directory.path().canonicalize().unwrap();
        let root = canonical.as_path();
        fs::create_dir(root.join("results")).unwrap();
        fs::write(root.join("results/kubeconfig"), b"replacement").unwrap();
        let mut transport = Kubernetes {
            binary: "/nonexistent/kubectl".into(),
            root: root.into(),
            destination: root.into(),
            config_sha: Sha256::digest(b"private").to_vec(),
            started: Instant::now(),
            sequence: 0,
        };
        assert!(
            transport
                .kube(&args(&["get", "pods"]), Duration::from_secs(1))
                .unwrap_err()
                .to_string()
                .contains("kubeconfig changed")
        );
        assert_eq!(transport.sequence, 0);
    }
}
