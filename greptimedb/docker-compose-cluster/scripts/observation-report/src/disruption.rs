//! Pure admission/finalization of the operator's collected disruption evidence.
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Metadata {
    #[serde(deserialize_with = "nonempty")]
    name: String,
    #[serde(deserialize_with = "nonempty")]
    uid: String,
}
fn nonempty<'de, D: serde::Deserializer<'de>>(input: D) -> std::result::Result<String, D::Error> {
    let value = String::deserialize(input)?;
    if value.is_empty() {
        return Err(serde::de::Error::custom("missing Pod identity"));
    }
    Ok(value)
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    node_name: Option<String>,
    #[serde(default)]
    containers: Vec<Container>,
}
#[derive(Deserialize)]
struct Container {
    name: Option<String>,
    resources: Option<Value>,
    image: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    #[serde(default)]
    container_statuses: Vec<Value>,
}
#[derive(Deserialize)]
struct Pod {
    metadata: Metadata,
    #[serde(default)]
    spec: Spec,
    #[serde(default)]
    status: Status,
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct ContainerIdentity {
    id: String,
    restarts: u64,
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct Identity {
    uid: String,
    containers: Vec<ContainerIdentity>,
}
type Identities = BTreeMap<String, Identity>;
#[derive(Deserialize, Serialize)]
struct CpuRecord {
    container_id: String,
    cgroup: String,
    cpu_max: Vec<String>,
    cpu_stat: BTreeMap<String, u64>,
}
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    Ok(serde_json::from_value(value)?)
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a Value> {
    v.get(k)
        .ok_or_else(|| format!("missing disruption field {k}").into())
}
fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    field(v, k)?
        .as_str()
        .ok_or_else(|| format!("invalid disruption string {k}").into())
}
fn pod_role(name: &str) -> Option<&'static str> {
    ["datanode", "meta", "frontend"]
        .into_iter()
        .find(|role| name.starts_with(&format!("telemetry-{role}-")))
}
fn identity<'a>(pods: impl IntoIterator<Item = &'a Pod>) -> Result<Identities> {
    let mut ids = BTreeMap::new();
    let mut uids = BTreeSet::new();
    for pod in pods {
        if pod.metadata.name.is_empty() || pod.metadata.uid.is_empty() {
            return Err("missing Pod identity".into());
        }
        if !uids.insert(&pod.metadata.uid) {
            return Err("duplicate Pod UID".into());
        }
        if pod.status.container_statuses.is_empty() {
            return Err("missing container identity".into());
        }
        let containers = pod
            .status
            .container_statuses
            .iter()
            .map(|s| {
                Ok(ContainerIdentity {
                    id: {
                        let id = text(s, "containerID")?;
                        if id.is_empty() {
                            return Err("missing container identity".into());
                        }
                        id.to_owned()
                    },
                    restarts: field(s, "restartCount")?
                        .as_u64()
                        .ok_or("invalid restart count")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if ids
            .insert(
                pod.metadata.name.clone(),
                Identity {
                    uid: pod.metadata.uid.clone(),
                    containers,
                },
            )
            .is_some()
        {
            return Err("duplicate Pod identity".into());
        }
    }
    Ok(ids)
}
fn oom(status: &Value) -> bool {
    ["state", "lastState"].into_iter().any(|k| {
        status
            .get(k)
            .and_then(|v| v.get("terminated"))
            .and_then(|v| v.get("reason"))
            .and_then(Value::as_str)
            == Some("OOMKilled")
    })
}
fn oom_records(pods: &[Pod], main_only: bool) -> Value {
    json!(
        pods.iter()
            .filter(|p| pod_role(&p.metadata.name) == Some("datanode"))
            .flat_map(|p| p
                .status
                .container_statuses
                .iter()
                .filter(|s| oom(s)
                    && (!main_only || s.get("name").and_then(Value::as_str) == Some("datanode")))
                .map(|s| json!({"pod":p.metadata.name,"uid":p.metadata.uid,"status":s})))
            .collect::<Vec<_>>()
    )
}
fn datanode_main(pod: &Pod) -> Result<&Container> {
    let mut main = pod
        .spec
        .containers
        .iter()
        .filter(|c| c.name.as_deref() == Some("datanode"));
    let value = main
        .next()
        .ok_or("missing configured datanode main container")?;
    if main.next().is_some() {
        return Err("duplicate configured datanode main container".into());
    }
    Ok(value)
}
// A previous OOM on the pre-fault Pod cannot prove this injected rollout.
fn replacement_oom(pod: &Pod, before: &Identities, resources: &Value) -> Result<bool> {
    let old = before
        .get(&pod.metadata.name)
        .ok_or("OOM candidate absent from pre-fault roster")?;
    if old.uid.is_empty() || !resources.is_object() {
        return Err("missing pre-fault OOM binding".into());
    }
    let main = datanode_main(pod)?;
    let mut statuses = pod
        .status
        .container_statuses
        .iter()
        .filter(|s| s.get("name").and_then(Value::as_str) == Some("datanode"));
    let status = statuses.next();
    if statuses.next().is_some() {
        return Err("duplicate datanode main container status".into());
    }
    Ok(pod.metadata.uid != old.uid
        && main.resources.as_ref() == Some(resources)
        && status.is_some_and(oom))
}
fn oom_candidates(request: &Value) -> Result<Value> {
    let pods: Vec<Pod> = decode(field(request, "pods")?.clone())?;
    let before: Identities = decode(field(request, "before")?.clone())?;
    let resources = field(request, "resources")?;
    let mut candidates = Vec::new();
    for pod in pods {
        if pod_role(&pod.metadata.name) == Some("datanode")
            && replacement_oom(&pod, &before, resources)?
        {
            candidates.push(pod);
        }
    }
    Ok(oom_records(&candidates, true))
}
fn quota(values: &[String]) -> Result<()> {
    if values.len() != 2 {
        return Err("effective cgroup CPU quota is not 100m".into());
    }
    let limit = values[0].parse::<u64>()?;
    let period = values[1].parse::<u64>()?;
    if period == 0 || (limit as f64 / period as f64 - 0.1).abs() > 0.00001 {
        return Err("effective cgroup CPU quota is not 100m".into());
    }
    Ok(())
}
fn cgroup<'a>(cid: &str, path: &'a str) -> Result<&'a str> {
    if cid.len() != 64
        || !cid
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("expected exact workload cgroup v2 identity".into());
    }
    for (root, base) in [
        ("/kubepods.slice/", "kubepods"),
        ("/kubelet.slice/kubelet-kubepods.slice/", "kubelet-kubepods"),
    ] {
        let Some(tail) = path
            .strip_prefix(root)
            .and_then(|p| p.strip_suffix(&format!("/cri-containerd-{cid}.scope")))
        else {
            continue;
        };
        for qos in ["", "burstable", "besteffort"] {
            let prefix = if qos.is_empty() {
                format!("{base}-pod")
            } else {
                format!("{base}-{qos}.slice/{base}-{qos}-pod")
            };
            let Some(uid) = tail
                .strip_prefix(&prefix)
                .and_then(|p| p.strip_suffix(".slice"))
            else {
                continue;
            };
            let groups: Vec<_> = uid.split('_').collect();
            if groups.len() == 5
                && groups.iter().zip([8, 4, 4, 4, 12]).all(|(part, n)| {
                    part.len() == n
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                })
            {
                return Ok(uid);
            }
        }
    }
    Err("expected exact workload cgroup v2 identity".into())
}
fn cpu_path(request: &Value) -> Result<String> {
    let uid = text(request, "uid")?;
    let membership = text(request, "membership")?.trim();
    let parts: Vec<_> = membership.splitn(3, ':').collect();
    if parts.len() != 3
        || parts[0] != "0"
        || !parts[1].is_empty()
        || cgroup(text(request, "cid")?, parts[2])? != uid.replace('-', "_")
    {
        return Err("expected exact workload cgroup v2 identity".into());
    }
    Ok(parts[2].to_owned())
}
fn cpu_record(request: &Value) -> Result<Value> {
    let cid = text(request, "cid")?;
    let path = cpu_path(request)?;
    let values: Vec<String> = text(request, "quota")?
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    quota(&values)?;
    let mut counters = BTreeMap::new();
    for line in text(request, "stat")?.lines() {
        let pair: Vec<_> = line.split_whitespace().collect();
        if pair.len() != 2
            || counters
                .insert(pair[0].to_owned(), pair[1].parse::<u64>()?)
                .is_some()
        {
            return Err("invalid/duplicate cgroup CPU counter".into());
        }
    }
    if !counters.contains_key("nr_throttled") {
        return Err("missing throttling counter".into());
    }
    Ok(json!({"container_id":cid,"cgroup":path,"cpu_max":values,"cpu_stat":counters}))
}
#[derive(Deserialize)]
struct AnalyticalRead {
    outcome: String,
    seconds: f64,
}
fn analytics(request: &Value) -> Result<Value> {
    let reads: Vec<AnalyticalRead> = decode(field(request, "reads")?.clone())?;
    if reads.iter().any(|r| {
        !r.seconds.is_finite() || r.seconds < 0.0 || !matches!(r.outcome.as_str(), "ok" | "error")
    }) {
        return Err("invalid analytical read observation".into());
    }
    if !reads.iter().any(|s| s.outcome == "ok") {
        return Err("CPU-pressure analytics never completed successfully".into());
    }
    Ok(json!(true))
}
fn cpu_complete(request: &Value) -> Result<Value> {
    let before: BTreeMap<String, CpuRecord> = decode(field(request, "before")?.clone())?;
    let after: BTreeMap<String, CpuRecord> = decode(field(request, "after")?.clone())?;
    if before.len() != 3
        || before.keys().ne(after.keys())
        || before.keys().any(|n| pod_role(n) != Some("datanode"))
    {
        return Err("incomplete CPU datanode roster".into());
    }
    let mut increased = false;
    for (name, first) in &before {
        let second = &after[name];
        cgroup(&first.container_id, &first.cgroup)?;
        cgroup(&second.container_id, &second.cgroup)?;
        quota(&first.cpu_max)?;
        quota(&second.cpu_max)?;
        if first.container_id != second.container_id
            || first.cgroup != second.cgroup
            || first.cpu_max != second.cpu_max
        {
            return Err("actual CPU throttling was not proven on stable containers".into());
        }
        let a = *first
            .cpu_stat
            .get("nr_throttled")
            .ok_or("missing throttling counter")?;
        let b = *second
            .cpu_stat
            .get("nr_throttled")
            .ok_or("missing throttling counter")?;
        if b < a {
            return Err("CPU throttling counter regressed".into());
        }
        increased |= b > a;
    }
    if !increased {
        return Err("actual CPU throttling was not proven on stable containers".into());
    }
    Ok(json!(true))
}
fn drain(pods: &[Pod]) -> Result<Value> {
    identity(pods)?;
    if [("datanode", 3), ("meta", 3), ("frontend", 2)]
        .iter()
        .any(|(role, count)| {
            pods.iter()
                .filter(|p| pod_role(&p.metadata.name) == Some(*role))
                .count()
                != *count
        })
    {
        return Err("drain requires complete 3 datanode / 3 meta / 2 frontend snapshot".into());
    }
    let witness: Vec<_> = pods
        .iter()
        .filter(|p| p.metadata.name == "client")
        .collect();
    if witness.len() != 1 {
        return Err("expected one workload witness".into());
    }
    let witness = witness[0]
        .spec
        .node_name
        .as_deref()
        .ok_or("witness has no node")?;
    for pod in pods
        .iter()
        .filter(|p| pod_role(&p.metadata.name) == Some("datanode"))
    {
        let node = pod
            .spec
            .node_name
            .as_deref()
            .ok_or("datanode has no node")?;
        if node == witness || node.ends_with("control-plane") {
            continue;
        }
        let colocated: Vec<_> = pods
            .iter()
            .filter(|p| p.spec.node_name.as_deref() == Some(node))
            .collect();
        if ["meta", "frontend", "datanode"].into_iter().all(|role| {
            colocated
                .iter()
                .filter(|p| pod_role(&p.metadata.name) == Some(role))
                .count()
                <= 1
        }) {
            let affected = identity(colocated.iter().copied())?;
            return Ok(json!({"node":node,"affected":affected}));
        }
    }
    Err("no safe drain placement retaining witness and each role's quorum".into())
}
pub fn evaluate(mode: &str, request: Value) -> Result<Value> {
    match mode {
        "identity" => Ok(json!(identity(&decode::<Vec<Pod>>(
            field(&request, "pods")?.clone()
        )?)?)),
        "drain" => drain(&decode::<Vec<Pod>>(field(&request, "pods")?.clone())?),
        "oom-records" => Ok(oom_records(
            &decode::<Vec<Pod>>(field(&request, "pods")?.clone())?,
            false,
        )),
        "oom" => oom_candidates(&request),
        "rollback" => {
            let pods: Vec<Pod> = decode(field(&request, "pods")?.clone())?;
            let resources = field(&request, "resources")?;
            let before: Identities = decode(field(&request, "before")?.clone())?;
            let injected = field(&request, "injected_resources")?;
            let mut victims = vec![];
            for pod in pods
                .iter()
                .filter(|p| pod_role(&p.metadata.name) == Some("datanode"))
            {
                let actual = datanode_main(pod)?
                    .resources
                    .as_ref()
                    .ok_or("missing datanode resources")?;
                if actual == resources {
                    continue;
                }
                if !replacement_oom(pod, &before, injected)? {
                    return Err(
                        "unready resource revision lacks OOM evidence; refusing blind pod deletion"
                            .into(),
                    );
                }
                victims.push(json!({"pod":pod.metadata.name,"old_uid":pod.metadata.uid}));
            }
            Ok(json!(victims))
        }
        "cpu-path" => Ok(json!(cpu_path(&request)?)),
        "cpu-record" => cpu_record(&request),
        "analytics" => analytics(&request),
        "cpu-complete" => cpu_complete(&request),
        "budget" => {
            if field(field(&request, "pdb")?, "status")?
                .get("disruptionsAllowed")
                .and_then(Value::as_u64)
                != Some(0)
            {
                return Err(
                    "expected no second datanode disruption while one local-PV pod is unavailable"
                        .into(),
                );
            }
            Ok(json!(true))
        }
        "eviction" => {
            let code = field(&request, "returncode")?
                .as_i64()
                .ok_or("invalid eviction return code")?;
            let stderr = text(&request, "stderr")?;
            if code <= 0 || !stderr.contains("disruption budget") {
                return Err("second voluntary eviction was not rejected by PDB".into());
            }
            Ok(json!(true))
        }
        "protected-survivor" => {
            let before = text(&request, "before")?;
            if before.is_empty() || before != text(&request, "after")? {
                return Err("PDB rejection replaced the protected survivor".into());
            }
            Ok(json!(true))
        }
        "partition" => {
            if !text(&request, "counters")?.lines().any(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                p.len() >= 3 && p[0].parse::<u64>().is_ok_and(|n| n > 0) && p[2] == "DROP"
            }) {
                return Err("partition installed but no matching traffic was dropped".into());
            }
            Ok(json!(true))
        }
        "survivors" => {
            let before: Identities = decode(field(&request, "before")?.clone())?;
            let after: Identities = decode(field(&request, "after")?.clone())?;
            let excluded: BTreeSet<String> = decode(field(&request, "excluded")?.clone())?;
            if before.is_empty() || after.is_empty() {
                return Err("missing survivor identity roster".into());
            }
            let mut unchanged = BTreeMap::new();
            for (name, value) in before {
                if excluded.contains(&name) {
                    continue;
                }
                if after.get(&name) != Some(&value) {
                    return Err(format!("unrelated survivor restarted: {name}").into());
                }
                unchanged.insert(name, value);
            }
            Ok(json!(unchanged))
        }
        "upgrade" => {
            let pods: Vec<Pod> = decode(field(&request, "pods")?.clone())?;
            let upgraded: Vec<_> = pods
                .into_iter()
                .filter(|p| pod_role(&p.metadata.name).is_some())
                .collect();
            if upgraded.len() != 8
                || [("meta", 3), ("datanode", 3), ("frontend", 2)]
                    .iter()
                    .any(|(role, n)| {
                        upgraded
                            .iter()
                            .filter(|p| pod_role(&p.metadata.name) == Some(*role))
                            .count()
                            != *n
                    })
                || upgraded.iter().any(|p| {
                    !p.spec
                        .containers
                        .first()
                        .and_then(|c| c.image.as_deref())
                        .is_some_and(|image| {
                            matches!(
                                image,
                                "greptime/greptimedb:v1.3.1"
                                    | "docker.io/greptime/greptimedb:v1.3.1"
                            )
                        })
                })
            {
                return Err("all native roles did not reach the target version".into());
            }
            Ok(json!(identity(&upgraded)?))
        }
        _ => Err("unknown disruption evidence mode".into()),
    }
}
