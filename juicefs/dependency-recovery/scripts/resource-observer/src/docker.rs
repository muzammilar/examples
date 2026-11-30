use super::{PROJECT, Result, invalid};
use chrono::{DateTime, FixedOffset};
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    env, fs,
    io::Read,
    os::unix::fs::FileTypeExt,
    path::Path,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const INFO_FIELDS: &[&str] = &[
    "NCPU",
    "Architecture",
    "MemTotal",
    "KernelVersion",
    "OperatingSystem",
    "Driver",
    "ServerVersion",
];
const COUNTER_FIELDS: &[&str] = &[
    "read",
    "cpu_stats",
    "memory_stats",
    "blkio_stats",
    "networks",
    "pids_stats",
];

pub fn local_endpoint() -> Result<String> {
    let explicit_context = env::var_os("DOCKER_CONTEXT").is_some_and(|context| !context.is_empty());
    let endpoint = match env::var("DOCKER_HOST") {
        Ok(host) if !host.is_empty() && !explicit_context => host,
        _ => {
            let output = Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    r#"{{(index .Endpoints "docker").Host}}"#,
                ])
                .output()?;
            if !output.status.success() {
                return Err(invalid(format!(
                    "Docker context inspect failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ))
                .into());
            }
            String::from_utf8(output.stdout)?.trim().to_owned()
        }
    };
    let socket = socket_path(&endpoint)?.canonicalize()?;
    let socket = socket
        .to_str()
        .ok_or_else(|| invalid("Docker socket path must be UTF-8"))?;
    Ok(format!("unix://{socket}"))
}

fn socket_path(endpoint: &str) -> Result<&Path> {
    let socket = endpoint
        .strip_prefix("unix://")
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| invalid("a local Unix Docker socket is required"))?;
    if !fs::metadata(socket)?.file_type().is_socket() {
        return Err(invalid("Docker endpoint is not a Unix socket").into());
    }
    Ok(socket)
}

struct SampleMark {
    epoch: DateTime<FixedOffset>,
    at: DateTime<FixedOffset>,
    cpu: u64,
}

pub struct Docker {
    client: Client,
    previous: HashMap<String, SampleMark>,
}

impl Docker {
    pub fn connect(endpoint: &str) -> Result<Self> {
        let client = Client::builder()
            .unix_socket(socket_path(endpoint)?)
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            client,
            previous: HashMap::new(),
        })
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        // reqwest transports these requests over the explicitly bound Unix socket.
        let response = self
            .client
            .get(format!("http://localhost{path}"))
            .query(query)
            .send()?;
        if !response.status().is_success() {
            let mut detail = Vec::new();
            let status = response.status();
            response.take(300).read_to_end(&mut detail)?;
            return Err(invalid(format!(
                "Docker {path}: HTTP {status}: {}",
                String::from_utf8_lossy(&detail)
            ))
            .into());
        }
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut body = Vec::new();
        response.take(LIMIT + 1).read_to_end(&mut body)?;
        if body.len() as u64 > LIMIT {
            return Err(invalid(format!("oversized Docker response for {path}")).into());
        }
        let payload: Value = serde_json::from_slice(&body)?;
        Ok(payload)
    }

    pub fn environment(&self) -> Result<Value> {
        let version = self.get("/version", &[])?;
        let info = self.get("/info", &[])?;
        let mut environment = project_fields(&info, INFO_FIELDS);
        let api = version
            .get("ApiVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Docker API version missing"))?;
        environment["docker_api"] = api.into();
        Ok(environment)
    }

    pub fn sample(&mut self, interrupted: &AtomicUsize) -> Result<Vec<Value>> {
        let filters =
            serde_json::json!({"label":[format!("com.docker.compose.project={PROJECT}")]});
        let body = filters.to_string();
        let containers = self.get("/containers/json", &[("filters", &body)])?;
        let containers = containers
            .as_array()
            .ok_or_else(|| invalid("invalid Docker container listing"))?;
        let mut actors = Vec::with_capacity(containers.len());
        for container in containers {
            if interrupted.load(Ordering::Relaxed) != 0 {
                break;
            }
            let id = container["Id"]
                .as_str()
                .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| invalid("invalid Docker container identity"))?;
            if container["Labels"]["com.docker.compose.project"] != PROJECT {
                return Err(invalid("Docker listing included an unowned container").into());
            }
            let names = container["Names"]
                .as_array()
                .filter(|names| names.first().is_some_and(Value::is_string))
                .ok_or_else(|| invalid("Docker container has no name"))?;
            let mut actor = serde_json::json!({"id":id,"names":names});
            if let Err(error) = self.observe(id, &mut actor) {
                // Short-lived utilities can disappear between list, inspect and stats.
                actor["collector_error"] = error.to_string().into();
            }
            actors.push(actor);
        }
        Ok(actors)
    }

    fn inspect(&self, id: &str) -> Result<Value> {
        let metadata = self.get(&format!("/containers/{id}/json"), &[])?;
        if metadata["Id"] != id
            || metadata["Config"]["Labels"]["com.docker.compose.project"] != PROJECT
        {
            return Err(invalid("container ownership changed during observation").into());
        }
        Ok(metadata)
    }

    fn observe(&mut self, id: &str, actor: &mut Value) -> Result<()> {
        let metadata = self.inspect(id)?;
        let started_at = metadata["State"]["StartedAt"]
            .as_str()
            .ok_or_else(|| invalid("container epoch missing"))?;
        actor["configuration"] = serde_json::json!({
            "role":metadata["Config"]["Labels"]["com.docker.compose.service"].as_str().unwrap_or("utility"),
            "image_id":metadata["Image"], "image_reference":metadata["Config"]["Image"],
            "memory_limit_bytes":metadata["HostConfig"]["Memory"], "nano_cpus":metadata["HostConfig"]["NanoCpus"], "started_at":started_at,
        });
        let stats = self.get(
            &format!("/containers/{id}/stats"),
            &[("stream", "false"), ("one-shot", "true")],
        )?;
        // Bind the sample to the epoch on both sides of the stats request.
        if self.inspect(id)?["State"]["StartedAt"] != started_at {
            return Err(invalid("container restarted during counter observation").into());
        }
        let read = stats["read"]
            .as_str()
            .ok_or_else(|| invalid("Docker sample timestamp missing"))?;
        let at = DateTime::parse_from_rfc3339(read)?;
        let epoch = DateTime::parse_from_rfc3339(started_at)?;
        if at < epoch {
            return Err(invalid("Docker sample predates the observed container epoch").into());
        }
        let cpu = stats
            .pointer("/cpu_stats/cpu_usage/total_usage")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("Docker sample has no integral CPU counter"))?;
        if let Some(previous) = self.previous.get(id)
            && previous.epoch == epoch
            && (at <= previous.at || cpu < previous.cpu)
        {
            return Err(
                invalid("Docker sample repeats or regresses within the container epoch").into(),
            );
        }
        self.previous
            .insert(id.to_owned(), SampleMark { epoch, at, cpu });
        let fields: Map<_, _> = COUNTER_FIELDS
            .iter()
            .filter_map(|&key| {
                stats
                    .get(key)
                    .filter(|value| !value.is_null())
                    .map(|value| (key.to_owned(), value.clone()))
            })
            .collect();
        actor["counters"] = Value::Object(fields);
        Ok(())
    }
}

fn project_fields(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|&key| (key.to_owned(), value[key].clone()))
            .collect::<Map<_, _>>(),
    )
}
