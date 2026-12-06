//! Raw Docker observation, deliberately independent from resource reduction.
use serde_json::{Value, json};
use std::{collections::HashSet, io, process::Command};

pub static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn check_interrupt() -> io::Result<()> {
    if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Resource observation interrupted",
        ));
    }
    Ok(())
}

pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub trait Api {
    fn get(&mut self, path: &str) -> io::Result<Value>;
}

pub struct DockerApi {
    socket: String,
}
impl DockerApi {
    pub fn new(endpoint: &str) -> io::Result<Self> {
        let socket = endpoint
            .strip_prefix("unix://")
            .filter(|path| path.starts_with('/') && !path.contains(['\n', '\r', '\0']))
            .ok_or_else(|| {
                invalid("This isolated local observer requires an absolute Unix Docker endpoint")
            })?;
        Ok(Self {
            socket: socket.into(),
        })
    }
}
impl Api for DockerApi {
    fn get(&mut self, path: &str) -> io::Result<Value> {
        check_interrupt()?;
        // curl owns HTTP framing/chunking and enforces an overall request deadline.
        // Ignore user curl configuration and proxies; the only transport is this socket.
        let output = Command::new("curl")
            .args([
                "--disable",
                "--silent",
                "--show-error",
                "--fail-with-body",
                "--noproxy",
                "*",
                "--max-time",
                "15",
                "--unix-socket",
                &self.socket,
                &format!("http://localhost{path}"),
            ])
            .output()?;
        check_interrupt()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "Docker {path}: {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        serde_json::from_slice(&output.stdout).map_err(|error| invalid(error.to_string()))
    }
}

pub fn filters(project: &str) -> String {
    let raw = json!({"label": [format!("com.docker.compose.project={project}")]}).to_string();
    raw.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn environment(api: &mut impl Api) -> io::Result<Value> {
    let version = api.get("/version")?;
    let info = api.get("/info")?;
    let mut result = serde_json::Map::new();
    for key in [
        "NCPU",
        "MemTotal",
        "KernelVersion",
        "OperatingSystem",
        "Driver",
        "ServerVersion",
    ] {
        result.insert(key.into(), info[key].clone());
    }
    result.insert("docker_api".into(), version["ApiVersion"].clone());
    Ok(Value::Object(result))
}

pub fn actors(
    api: &mut impl Api,
    project: &str,
    seen: &mut HashSet<String>,
) -> io::Result<Vec<Value>> {
    let containers = api.get(&format!("/containers/json?filters={}", filters(project)))?;
    let containers = containers
        .as_array()
        .ok_or_else(|| invalid("Expected Docker container list"))?;
    let mut actors = Vec::new();
    for container in containers {
        check_interrupt()?;
        let id = container["Id"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("Invalid Docker container identity"))?;
        let mut actor = json!({"id": id, "names": container["Names"]});
        let observed = (|| -> io::Result<()> {
            if !seen.contains(id) {
                let metadata = api.get(&format!("/containers/{id}/json"))?;
                for path in [
                    "/Image",
                    "/Config/Image",
                    "/HostConfig/Memory",
                    "/HostConfig/NanoCpus",
                    "/State/StartedAt",
                ] {
                    if metadata.pointer(path).is_none_or(Value::is_null) {
                        return Err(invalid(format!(
                            "Missing required Docker configuration: {path}"
                        )));
                    }
                }
                actor["configuration"] = json!({
                    "image_id": metadata["Image"], "image_reference": metadata["Config"]["Image"],
                    "memory_limit_bytes": metadata["HostConfig"]["Memory"], "nano_cpus": metadata["HostConfig"]["NanoCpus"],
                    "started_at": metadata["State"]["StartedAt"],
                });
                seen.insert(id.into());
            }
            let stats = api.get(&format!(
                "/containers/{id}/stats?stream=false&one-shot=true"
            ))?;
            let mut counters = serde_json::Map::new();
            for key in [
                "read",
                "cpu_stats",
                "memory_stats",
                "blkio_stats",
                "networks",
                "pids_stats",
            ] {
                counters.insert(key.into(), stats[key].clone());
            }
            actor["counters"] = Value::Object(counters);
            Ok(())
        })();
        if let Err(error) = observed {
            if error.kind() == io::ErrorKind::InvalidData {
                return Err(error);
            }
            actor["collector_error"] = json!(error.to_string());
        }
        actors.push(actor);
    }
    Ok(actors)
}

#[cfg(test)]
mod tests;
