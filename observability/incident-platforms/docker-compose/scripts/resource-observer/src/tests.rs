use super::*;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::net::UnixListener,
    thread,
};

struct Snapshot(BTreeMap<String, Value>);
impl Api for Snapshot {
    fn get(&mut self, path: &str) -> io::Result<Value> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::other("actor disappeared"))
    }
}
fn snapshot(rows: &[Value], project: &str) -> Snapshot {
    let mut responses = BTreeMap::new();
    responses.insert(
        format!("/containers/json?filters={}", filters(project)),
        json!(
            rows.iter()
                .map(|r| json!({"Id":r["id"],"Names":r["names"]}))
                .collect::<Vec<_>>()
        ),
    );
    for row in rows {
        let id = row["id"].as_str().unwrap();
        if let Some(config) = row.get("configuration") {
            responses.insert(format!("/containers/{id}/json"),json!({"Image":config["image_id"],"Config":{"Image":config["image_reference"]},"HostConfig":{"Memory":config["memory_limit_bytes"],"NanoCpus":config["nano_cpus"]},"State":{"StartedAt":config["started_at"]}}));
        }
        if let Some(counters) = row.get("counters") {
            responses.insert(
                format!("/containers/{id}/stats?stream=false&one-shot=true"),
                counters.clone(),
            );
        }
    }
    Snapshot(responses)
}
#[test]
fn metadata_once_and_disappearing_actor_are_preserved() {
    let id = "a".repeat(64);
    let row = json!({"id":id,"names":["/writer"],"configuration":{"image_id":"sha256:a","image_reference":"local:fixed","memory_limit_bytes":128,"nano_cpus":10,"started_at":"2026-12-05T00:00:00Z"},"counters":{"read":"0001-01-01T00:00:00Z","cpu_stats":{},"memory_stats":{},"blkio_stats":{},"networks":null,"pids_stats":null}});
    let mut api = snapshot(std::slice::from_ref(&row), "lab");
    let mut seen = HashSet::new();
    assert_eq!(
        actors(&mut api, "lab", &mut seen).unwrap(),
        vec![row.clone()]
    );
    let next = actors(&mut api, "lab", &mut seen).unwrap();
    assert!(next[0].get("configuration").is_none());
    assert_eq!(next[0]["counters"], row["counters"]);
    api.0.remove(&format!(
        "/containers/{id}/stats?stream=false&one-shot=true"
    ));
    let next = actors(&mut api, "lab", &mut seen).unwrap();
    assert_eq!(next[0]["collector_error"], "actor disappeared");
    assert!(next[0].get("counters").is_none());
}
#[test]
fn malformed_configuration_never_becomes_a_successful_sample() {
    let id = "a".repeat(64);
    let row = json!({"id":id,"names":["/writer"],"configuration":{},"counters":{}});
    let mut api = snapshot(&[row], "lab");
    let mut seen = HashSet::new();
    assert!(actors(&mut api, "lab", &mut seen).is_err());
    assert!(seen.is_empty());
}
#[test]
fn unix_http_uses_maintained_chunked_decoder_and_rejects_http_errors() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("docker.sock");
    let server = UnixListener::bind(&path)?;
    let task = thread::spawn(move || {
        for response in [
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\n{}",
        ] {
            let (mut stream, _) = server.accept().unwrap();
            let mut request = [0; 4096];
            let count = stream.read(&mut request).unwrap();
            assert!(
                String::from_utf8_lossy(&request[..count]).starts_with("GET /version HTTP/1.1\r\n")
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let mut api = DockerApi::new(&format!("unix://{}", path.display()))?;
    assert_eq!(api.get("/version")?, json!({"a":1}));
    assert!(api.get("/version").is_err());
    task.join().unwrap();
    for endpoint in [
        "tcp://localhost:2375",
        "https://remote",
        "unix://relative",
        "unix:///socket\n",
    ] {
        assert!(DockerApi::new(endpoint).is_err());
    }
    Ok(())
}

// Optional migration audit: reconstruct only the API fields retained in the raw
// journal. This verifies collection projection, not a fresh Docker observation.
#[test]
#[ignore = "requires an explicitly supplied retained journal directory"]
fn replay_retained_collection_projection() -> io::Result<()> {
    let directory = std::env::var("OBSERVER_REPLAY_DIRECTORY").map_err(io::Error::other)?;
    let mut journals: Vec<_> = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("resources-")
                && p.extension().is_some_and(|e| e == "jsonl")
        })
        .collect();
    journals.sort();
    assert!(!journals.is_empty());
    let mut count = 0;
    for path in &journals {
        let mut seen = HashSet::new();
        for line in fs::read_to_string(path)?.lines() {
            let row: Value = serde_json::from_str(line)?;
            if row["type"] != "resources" {
                continue;
            }
            let expected = row["actors"].as_array().unwrap();
            let mut api = snapshot(expected, "replay");
            let mut actual = actors(&mut api, "replay", &mut seen)?;
            for (actual, expected) in actual.iter_mut().zip(expected) {
                if expected.get("collector_error").is_some() {
                    // Original exception text varies between HTTP libraries.
                    assert!(actual.get("collector_error").is_some());
                    actual["collector_error"] = expected["collector_error"].clone();
                }
            }
            assert_eq!(&actual, expected, "{}", path.display());
            count += 1;
        }
    }
    eprintln!(
        "Replayed {count} frames across {} retained journals",
        journals.len()
    );
    Ok(())
}
