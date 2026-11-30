//! Workload admission from captured API envelopes and source publication rows.
use crate::invalid;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

#[derive(Deserialize)]
struct Job {
    metadata: Metadata,
    #[serde(default)]
    status: JobStatus,
}
#[derive(Deserialize)]
struct Metadata {
    name: String,
    uid: String,
}
#[derive(Default, Deserialize)]
struct JobStatus {
    #[serde(default)]
    succeeded: u64,
    #[serde(default)]
    failed: u64,
}
pub fn job(original: Value, current: Value) -> io::Result<Value> {
    let original: Job = serde_json::from_value(original).map_err(io::Error::other)?;
    let current: Job = serde_json::from_value(current).map_err(io::Error::other)?;
    if original.metadata.uid.is_empty()
        || original.metadata.name.is_empty()
        || original.metadata.uid != current.metadata.uid
        || original.metadata.name != current.metadata.name
    {
        return Err(invalid("Workload Job identity changed"));
    }
    Ok(json!(if current.status.failed > 0 {
        "failed"
    } else if current.status.succeeded == 1 {
        "succeeded"
    } else if current.status.succeeded > 0 {
        "failed"
    } else {
        "running"
    }))
}

pub fn backend(pods: Vec<Value>, cluster: &str, container: &str) -> io::Result<Value> {
    let [pod] = pods.as_slice() else {
        return Err(invalid("Expected exactly one owned backend fault target"));
    };
    if cluster.is_empty() || pod["spec"]["nodeName"] != format!("{cluster}-control-plane") {
        return Err(invalid("Fault target is on an unexpected node"));
    }
    let statuses = &pod["status"]["containerStatuses"];
    if statuses.is_null() {
        return Ok(Value::Null);
    }
    let statuses = statuses
        .as_array()
        .ok_or_else(|| invalid("Malformed backend container statuses"))?;
    let matches: Vec<_> = statuses.iter().filter(|s| s["name"] == container).collect();
    if matches.is_empty() {
        return Ok(Value::Null);
    }
    let [status] = matches.as_slice() else {
        return Err(invalid("Duplicate native target container"));
    };
    let ready = if status["ready"].is_null() {
        false
    } else {
        status["ready"]
            .as_bool()
            .ok_or_else(|| invalid("Malformed native readiness"))?
    };
    if !ready
        || !status["state"]["running"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
    {
        return Ok(Value::Null);
    }
    let raw = status["containerID"].as_str().unwrap_or_default();
    let cid = raw.strip_prefix("containerd://").unwrap_or(raw);
    if cid.len() != 64
        || !cid
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(invalid("Unexpected native container identity"));
    }
    if pod["metadata"]["uid"].as_str().is_none_or(str::is_empty) {
        return Err(invalid("Missing backend Pod UID"));
    }
    Ok(json!({"pod":pod,"status":status,"cid":cid}))
}

pub fn recovery(before: Value, after: Value, cluster: &str, container: &str) -> io::Result<Value> {
    let old = backend(vec![before], cluster, container)?;
    let new = backend(vec![after], cluster, container)?;
    if old.is_null() || new.is_null() {
        return Err(invalid("Native target is not ready before fault"));
    }
    if old["pod"]["metadata"]["uid"] != new["pod"]["metadata"]["uid"] {
        return Err(invalid(
            "Unexpected Pod replacement; retained-container case changed",
        ));
    }
    let old_restarts = old["status"]["restartCount"]
        .as_u64()
        .ok_or_else(|| invalid("Missing restart count"))?;
    let new_restarts = new["status"]["restartCount"]
        .as_u64()
        .ok_or_else(|| invalid("Missing restart count"))?;
    Ok(json!(
        new["cid"] != old["cid"] && new_restarts > old_restarts
    ))
}

#[derive(Deserialize)]
struct Publication {
    signal: String,
    completed: bool,
    emitted_items: u64,
    planned_items: u64,
    unacknowledged_requests: u64,
}
#[derive(Deserialize)]
pub struct PublicationFixture {
    run: String,
    requests: u64,
    logs_per_request: u64,
    metric_points: u64,
}
pub fn publication(
    raw: &str,
    kind: &str,
    fixture: PublicationFixture,
    run: &str,
) -> io::Result<Value> {
    if !matches!(kind, "control" | "full" | "failover") {
        return Err(invalid("Unknown publication case kind"));
    }
    if fixture.run != run
        || !(1..=10000).contains(&fixture.requests)
        || !(1..=100).contains(&fixture.logs_per_request)
        || !(1..=100).contains(&fixture.metric_points)
    {
        return Err(invalid("Invalid publication fixture for this case"));
    }
    let mut summaries = Vec::new();
    for line in raw.lines().filter(|line| line.starts_with('{')) {
        let row: Value = serde_json::from_str(line).map_err(io::Error::other)?;
        if row.get("planned_items").is_some() {
            summaries.push(serde_json::from_str::<Publication>(line).map_err(io::Error::other)?);
        }
    }
    if summaries.len() != 3
        || crate::SIGNALS
            .iter()
            .any(|signal| summaries.iter().filter(|r| r.signal == *signal).count() != 1)
        || summaries.iter().any(|r| {
            let expected = match r.signal.as_str() {
                "metrics" => fixture.requests * fixture.metric_points,
                "logs" => fixture.requests * fixture.logs_per_request,
                "traces" => fixture.requests,
                _ => return true,
            };
            !r.completed || r.planned_items != expected || r.emitted_items != expected
        })
    {
        return Err(invalid("Publication incomplete; preserve original source"));
    }
    if kind != "failover" && summaries.iter().any(|r| r.unacknowledged_requests != 0) {
        return Err(invalid("Healthy source admission failed"));
    }
    Ok(Value::Null)
}

#[derive(Deserialize)]
struct ReaderRow {
    signal: String,
    kind: String,
    result: String,
    run: String,
}
pub fn live_ready(raw: &[u8], run: &str) -> io::Result<Value> {
    let mut found = [false; 3];
    for line in raw.split_inclusive(|&byte| byte == b'\n') {
        if line.last() != Some(&b'\n') {
            break;
        }
        let row: ReaderRow = serde_json::from_slice(line).map_err(io::Error::other)?;
        if row.kind == "recent" {
            if row.run != run {
                return Err(invalid("Recent visibility belongs to another case"));
            }
            for (i, signal) in crate::SIGNALS.iter().enumerate() {
                if row.signal == *signal && row.result == "visible" {
                    found[i] = true;
                }
            }
        }
    }
    Ok(json!(found.iter().all(|v| *v)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pod() -> Value {
        json!({"metadata":{"uid":"pod-uid"},"spec":{"nodeName":"owned-control-plane"},"status":{"containerStatuses":[{"name":"main","ready":true,"containerID":format!("containerd://{}", "a".repeat(64)),"restartCount":0,"state":{"running":{"startedAt":"now"}}}]}})
    }
    #[test]
    fn backend_requires_one_ready_target_and_exact_native_identity() {
        assert!(backend(vec![pod()], "owned", "main").is_ok());
        assert!(backend(vec![pod(), pod()], "owned", "main").is_err());
        assert!(backend(vec![pod()], "foreign", "main").is_err());
        assert_eq!(backend(vec![pod()], "owned", "other").unwrap(), Value::Null);
        let mut pending = pod();
        pending["status"] = json!({});
        assert_eq!(
            backend(vec![pending], "owned", "main").unwrap(),
            Value::Null
        );
        let mut stopped = pod();
        stopped["status"]["containerStatuses"][0]["ready"] = json!(false);
        assert_eq!(
            backend(vec![stopped], "owned", "main").unwrap(),
            Value::Null
        );
        for (key, value) in [
            ("ready", json!("true")),
            ("containerID", json!("containerd://short")),
        ] {
            let mut bad = pod();
            bad["status"]["containerStatuses"][0][key] = value;
            assert!(backend(vec![bad], "owned", "main").is_err());
        }
    }
    #[test]
    fn recovery_requires_same_pod_new_container_and_increased_restarts() {
        let before = pod();
        let mut after = before.clone();
        assert_eq!(
            recovery(before.clone(), after.clone(), "owned", "main").unwrap(),
            false
        );
        after["status"]["containerStatuses"][0]["containerID"] = json!("b".repeat(64));
        assert_eq!(
            recovery(before.clone(), after.clone(), "owned", "main").unwrap(),
            false
        );
        after["status"]["containerStatuses"][0]["restartCount"] = json!(1);
        assert_eq!(
            recovery(before.clone(), after.clone(), "owned", "main").unwrap(),
            true
        );
        after["metadata"]["uid"] = json!("replacement");
        assert!(recovery(before, after, "owned", "main").is_err());
    }
    #[test]
    fn job_counters_are_typed_and_identity_changes_never_complete() {
        let original = json!({"metadata":{"name":"job","uid":"original"}});
        for (status, expected) in [
            (json!({}), "running"),
            (json!({"succeeded":1}), "succeeded"),
            (json!({"failed":1}), "failed"),
            (json!({"succeeded":1,"failed":1}), "failed"),
        ] {
            let mut current = original.clone();
            current["status"] = status;
            assert_eq!(job(original.clone(), current).unwrap(), expected);
        }
        for bad in [
            json!({"metadata":{"name":"job","uid":"replaced"},"status":{"succeeded":1}}),
            json!({"metadata":{"name":"other","uid":"original"}}),
            json!({"metadata":{"name":"job","uid":"original"},"status":{"succeeded":"1"}}),
        ] {
            assert!(job(original.clone(), bad).is_err());
        }
    }
    #[test]
    fn publication_keeps_ambiguous_failover_but_rejects_incomplete_healthy_source() {
        let check = |raw: &str, kind: &str| {
            publication(
                raw,
                kind,
                PublicationFixture {
                    run: "owned".into(),
                    requests: 10,
                    logs_per_request: 1,
                    metric_points: 1,
                },
                "owned",
            )
        };
        let rows=crate::SIGNALS.map(|signal| json!({"signal":signal,"completed":true,"emitted_items":10,"planned_items":10,"unacknowledged_requests":1}));
        let raw = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(check(&raw, "failover").is_ok());
        assert!(check(&raw, "control").is_err());
        assert!(check(&rows[0].to_string(), "failover").is_err());
        assert!(check(&raw.replace(":10", ":0"), "failover").is_err());
        assert!(
            check(
                &raw.replace(
                    "\"completed\":true",
                    "\"completed\":false,\"completed\":true"
                ),
                "failover",
            )
            .is_err()
        );
        let duplicate = vec![rows[0].to_string(); 3].join("\n");
        assert!(check(&duplicate, "failover").is_err());
        let mut bad = rows;
        bad[0]["completed"] = json!("true");
        let raw = bad
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(check(&raw, "failover").is_err());
    }
    #[test]
    fn recent_visibility_needs_every_signal_not_old_queries_or_partial_rows() {
        let check = |raw: &str| live_ready(raw.as_bytes(), "owned");
        let raw = crate::SIGNALS
            .map(|signal| {
                json!({"signal":signal,"kind":"recent","result":"visible","run":"owned"})
                    .to_string()
            })
            .join("\n")
            + "\n";
        assert_eq!(check(&(raw.clone() + "{\"unfinished\":")).unwrap(), true);
        assert_eq!(check(raw.trim_end()).unwrap(), false);
        assert_eq!(check(&raw.replace("traces", "unknown")).unwrap(), false);
        assert_eq!(check(&raw.replace("recent", "old")).unwrap(), false);
        assert!(check(&raw.replace("owned", "previous")).is_err());
        assert!(check("{invalid}\n").is_err());
        assert_eq!(
            live_ready(&[raw.as_bytes(), b"\xf0\x9f"].concat(), "owned").unwrap(),
            true
        );
    }
}
