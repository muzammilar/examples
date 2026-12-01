//! Explicit local Unix transport. Counter values remain raw Docker API values.
use super::{Result, invalid};
use chrono::DateTime;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Read,
    os::unix::fs::FileTypeExt,
    path::Path,
    process::Command,
    time::Duration,
};

#[derive(Debug)]
struct ForeignContainer;
impl std::fmt::Display for ForeignContainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Foreign container in observer scope")
    }
}
impl std::error::Error for ForeignContainer {}

pub fn endpoint() -> Result<String> {
    let value = if !env::var_os("DOCKER_CONTEXT").is_some_and(|value| !value.is_empty())
        && let Ok(host) = env::var("DOCKER_HOST")
        && !host.is_empty()
    {
        host
    } else {
        // This fixed Docker configuration query is trusted CLI tooling, not a workload command.
        let output = Command::new("docker")
            .args([
                "context",
                "inspect",
                "--format",
                r#"{{(index .Endpoints "docker").Host}}"#,
            ])
            .output()?;
        if !output.status.success() {
            return Err(invalid("Docker context inspection failed").into());
        }
        String::from_utf8(output.stdout)?.trim().into()
    };
    let socket = value
        .strip_prefix("unix://")
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| invalid("Observer requires a local Unix Docker endpoint"))?;
    let physical = socket.canonicalize()?;
    if !fs::metadata(&physical)?.file_type().is_socket() {
        return Err(invalid("Docker endpoint is not a socket").into());
    }
    Ok(format!(
        "unix://{}",
        physical
            .to_str()
            .ok_or_else(|| invalid("Non-UTF8 Docker socket"))?
    ))
}
pub fn configuration(row: &Value) -> Result<Value> {
    if [
        "/Image",
        "/Config/Image",
        "/HostConfig/Memory",
        "/HostConfig/NanoCpus",
        "/State/StartedAt",
    ]
    .iter()
    .any(|name| row.pointer(name).is_none())
    {
        return Err(invalid("Incomplete Docker configuration").into());
    }
    Ok(
        json!({"image_id":row["Image"], "image_reference":row["Config"]["Image"],
      "memory_limit_bytes":row["HostConfig"]["Memory"], "nano_cpus":row["HostConfig"]["NanoCpus"], "started_at":row["State"]["StartedAt"]}),
    )
}
pub fn counters(stats: &Value) -> Value {
    Value::Object(
        [
            "read",
            "cpu_stats",
            "memory_stats",
            "blkio_stats",
            "networks",
            "pids_stats",
        ]
        .into_iter()
        .map(|name| (name.into(), stats[name].clone()))
        .collect(),
    )
}
pub fn environment(version: &Value, info: &Value) -> Value {
    let mut value: serde_json::Map<_, _> = [
        "NCPU",
        "MemTotal",
        "KernelVersion",
        "OperatingSystem",
        "Driver",
        "ServerVersion",
    ]
    .into_iter()
    .map(|name| (name.into(), info[name].clone()))
    .collect();
    value.insert("docker_api".into(), version["ApiVersion"].clone());
    Value::Object(value)
}
pub struct Docker {
    client: Client,
    project: String,
    epoch_keys: bool,
    epochs: BTreeMap<String, String>,
}
impl Docker {
    pub fn new(endpoint: &str, project: &str, epoch_keys: bool) -> Result<Self> {
        let client = Client::builder()
            .unix_socket(
                endpoint
                    .strip_prefix("unix://")
                    .ok_or_else(|| invalid("Non-local observer endpoint"))?,
            )
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            client,
            project: project.into(),
            epoch_keys,
            epochs: BTreeMap::new(),
        })
    }
    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .client
            .get(format!("http://localhost{path}"))
            .query(query)
            .send()?;
        let status = response.status();
        let limit = if status.as_u16() == 200 {
            16 * 1024 * 1024
        } else {
            300
        };
        let mut bytes = Vec::new();
        response.take(limit + 1).read_to_end(&mut bytes)?;
        if status.as_u16() != 200 {
            return Err(invalid(format!(
                "Docker {path}: HTTP {status}: {}",
                String::from_utf8_lossy(&bytes)
            ))
            .into());
        }
        if bytes.len() as u64 > limit {
            return Err(invalid("Docker observer response exceeds 16 MiB").into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
    pub fn environment(&self) -> Result<Value> {
        let version = self.get("/version", &[])?;
        let info = self.get("/info", &[])?;
        if !version.is_object() || !info.is_object() || !version["ApiVersion"].is_string() {
            return Err(invalid("Invalid Docker environment response").into());
        }
        Ok(environment(&version, &info))
    }
    fn listing(&self, all: bool) -> Result<Vec<Value>> {
        let filters =
            json!({"label":[format!("com.docker.compose.project={}", self.project)]}).to_string();
        self.get(
            "/containers/json",
            &[
                ("filters", &filters),
                ("all", if all { "true" } else { "false" }),
            ],
        )?
        .as_array()
        .cloned()
        .ok_or_else(|| invalid("Invalid Docker container roster").into())
    }
    fn inspect(&self, id: &str, root: &Path) -> Result<Value> {
        let row = self.get(&format!("/containers/{id}/json"), &[])?;
        if row["Id"] != id
            || row["Config"]["Labels"]["com.docker.compose.project"] != self.project
            || row["Config"]["Labels"]["com.docker.compose.project.working_dir"]
                != root.to_string_lossy().as_ref()
        {
            return Err(Box::new(ForeignContainer));
        }
        Ok(row)
    }
    fn id<'a>(&self, row: &'a Value) -> Result<&'a str> {
        row["Id"]
            .as_str()
            .filter(|id| {
                id.len() == 64
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
            .ok_or_else(|| invalid("Invalid Docker container ID").into())
    }
    pub fn preflight(&self, root: &Path) -> Result<()> {
        for row in self.listing(true)? {
            self.inspect(self.id(&row)?, root)?;
        }
        Ok(())
    }
    pub fn sample(&mut self, root: &Path) -> Result<Vec<Value>> {
        let mut actors = Vec::new();
        let mut ids = BTreeSet::new();
        for row in self.listing(false)? {
            let id = self.id(&row)?.to_owned();
            if !ids.insert(id.clone()) {
                return Err(invalid("Duplicate Docker container ID").into());
            }
            let names = row["Names"]
                .as_array()
                .filter(|v| !v.is_empty() && v.iter().all(Value::is_string))
                .ok_or_else(|| invalid("Invalid Docker container names"))?;
            let mut actor = json!({"id":id,"names":names});
            let result: Result<()> = (|| {
                let metadata = self.inspect(&id, root)?;
                let config = configuration(&metadata)?;
                let epoch = config["started_at"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing container epoch"))?;
                if self.epochs.get(&id).map(String::as_str) != Some(epoch) {
                    actor["configuration"] = config.clone();
                    self.epochs.insert(id.clone(), epoch.into());
                }
                let stats = self.get(
                    &format!("/containers/{id}/stats"),
                    &[("stream", "false"), ("one-shot", "true")],
                )?;
                if self.inspect(&id, root)?["State"]["StartedAt"] != epoch {
                    return Err(invalid("Container restarted during observation").into());
                }
                let at = DateTime::parse_from_rfc3339(
                    stats["read"]
                        .as_str()
                        .ok_or_else(|| invalid("Missing Docker counter timestamp"))?,
                )?;
                if at < DateTime::parse_from_rfc3339(epoch)? {
                    return Err(invalid("Counters precede the container epoch").into());
                }
                actor["counters"] = counters(&stats);
                if self.epoch_keys {
                    let mut config = config.clone();
                    config["container_id"] = id.clone().into();
                    actor["configuration"] = config;
                    actor["id"] = json!([id, epoch]).to_string().into();
                }
                Ok(())
            })();
            if let Err(error) = result {
                if error.is::<ForeignContainer>() {
                    return Err(error);
                }
                actor["collector_error"] = error.to_string().into();
            }
            actors.push(actor);
        }
        Ok(actors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_counter_projection_keeps_large_integers_and_missing_fields() {
        let counters = counters(
            &json!({"cpu_stats":{"cpu_usage":{"total_usage":9007199254740993u64}},"networks":null,"unrelated":"ignored"}),
        );
        assert_eq!(
            counters["cpu_stats"]["cpu_usage"]["total_usage"],
            9007199254740993u64
        );
        assert_eq!(counters.as_object().unwrap().len(), 6);
        assert!(counters["blkio_stats"].is_null());
        assert!(counters.get("unrelated").is_none());
    }
    #[test]
    fn metadata_projection_retains_the_legacy_field_names() {
        let source = json!({"Image":"sha256:actual","Config":{"Image":"pinned:tag"},"HostConfig":{"Memory":4294967296u64,"NanoCpus":4000000000u64},"State":{"StartedAt":"epoch"}});
        assert_eq!(
            configuration(&source).unwrap(),
            json!({"image_id":"sha256:actual","image_reference":"pinned:tag","memory_limit_bytes":4294967296u64,"nano_cpus":4000000000u64,"started_at":"epoch"})
        );
    }
}
