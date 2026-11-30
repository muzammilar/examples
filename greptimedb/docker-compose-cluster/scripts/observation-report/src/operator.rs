//! Pure guards for the pinned Greptime operator's collected Kubernetes objects.
use crate::Result;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    name: String,
    deletion_timestamp: Option<String>,
    generation: Option<u64>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}
#[derive(Default, Deserialize)]
struct PodStatus {
    #[serde(rename = "podIP")]
    pod_ip: Option<std::net::IpAddr>,
    #[serde(default)]
    conditions: Vec<Condition>,
}
#[derive(Deserialize)]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
}
#[derive(Default, Deserialize)]
struct PodSpec {
    #[serde(default)]
    containers: Vec<Container>,
}
#[derive(Deserialize)]
struct Container {
    image: String,
    resources: Option<Value>,
}
#[derive(Deserialize)]
struct Pod {
    metadata: Metadata,
    #[serde(default)]
    status: PodStatus,
    #[serde(default)]
    spec: PodSpec,
}
impl Pod {
    fn ready(&self) -> bool {
        let mut conditions = self.status.conditions.iter().filter(|c| c.kind == "Ready");
        self.metadata.deletion_timestamp.is_none()
            && conditions.next().is_some_and(|c| c.status == "True")
            && conditions.next().is_none()
    }
}

pub fn datanode_addresses(input: Vec<Value>) -> Result<Option<Vec<std::net::IpAddr>>> {
    let mut ready = BTreeMap::new();
    for row in input {
        let Some(name) = row["metadata"]["name"]
            .as_str()
            .and_then(|name| name.strip_prefix("telemetry-datanode-"))
        else {
            continue;
        };
        let ordinal: usize = name.parse()?;
        let pod: Pod = serde_json::from_value(row)?;
        if pod.ready() {
            let ip = pod.status.pod_ip.ok_or("ready datanode has no Pod IP")?;
            if ready.insert(ordinal, ip).is_some() {
                return Err("duplicate datanode Pod ordinal".into());
            }
        }
    }
    if ready.is_empty() || ready.keys().copied().ne(0..ready.len()) {
        return Ok(None);
    }
    Ok(Some(ready.into_values().collect()))
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    #[serde(default)]
    observed_generation: u64,
    #[serde(default)]
    updated_replicas: u64,
    #[serde(default)]
    ready_replicas: u64,
    replicas: Option<u64>,
    current_revision: Option<String>,
    update_revision: Option<String>,
}
#[derive(Deserialize)]
struct ControllerSpec {
    #[serde(default = "one")]
    replicas: u64,
}
fn one() -> u64 {
    1
}
#[derive(Deserialize)]
struct Controller {
    metadata: Metadata,
    kind: String,
    spec: ControllerSpec,
    #[serde(default)]
    status: Status,
}
#[derive(Default, Deserialize)]
struct Main {
    resources: Option<Value>,
}
#[derive(Default, Deserialize)]
struct Template {
    #[serde(default)]
    main: Main,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Role {
    replicas: u64,
    #[serde(default)]
    template: Template,
}
#[derive(Deserialize)]
struct Spec {
    version: String,
    meta: Role,
    datanode: Role,
    frontend: Role,
}
#[derive(Default, Deserialize)]
struct ClusterStatus {
    #[serde(default)]
    meta: Status,
    #[serde(default)]
    datanode: Status,
    #[serde(default)]
    frontend: Status,
}
impl ClusterStatus {
    fn role(&self, role: &str) -> &Status {
        match role {
            "meta" => &self.meta,
            "datanode" => &self.datanode,
            "frontend" => &self.frontend,
            _ => unreachable!("fixed operator roles"),
        }
    }
}
#[derive(Deserialize)]
struct Cluster {
    spec: Spec,
    #[serde(default)]
    status: ClusterStatus,
}
impl Cluster {
    fn roles(&self) -> [(&str, &Role); 3] {
        [
            ("meta", &self.spec.meta),
            ("datanode", &self.spec.datanode),
            ("frontend", &self.spec.frontend),
        ]
    }
    fn desired(&self, pods: &[Pod]) -> Result<bool> {
        let mut names = HashSet::new();
        if pods.iter().any(|p| !names.insert(&p.metadata.name)) {
            return Ok(false);
        }
        for (role, desired) in self.roles() {
            let prefix = format!("telemetry-{role}-");
            let members: Vec<_> = pods
                .iter()
                .filter(|p| p.metadata.name.starts_with(&prefix))
                .collect();
            if desired.replicas == 0 || members.len() as u64 != desired.replicas {
                return Ok(false);
            }
            let resources = desired.template.main.resources.as_ref();
            if resources.is_some_and(|r| !r.is_object()) {
                return Err("desired Kubernetes resources must be an object".into());
            }
            for pod in members {
                let Some(main) = pod.spec.containers.first() else {
                    return Ok(false);
                };
                let image = main.image.strip_prefix("docker.io/").unwrap_or(&main.image);
                if image != format!("greptime/greptimedb:{}", self.spec.version)
                    || resources.is_some_and(|r| {
                        !r.as_object().unwrap().is_empty() && main.resources.as_ref() != Some(r)
                    })
                    || desired
                        .template
                        .annotations
                        .iter()
                        .any(|(k, v)| pod.metadata.annotations.get(k) != Some(v))
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
#[derive(Deserialize)]
struct Snapshot {
    cr: Cluster,
    pods: Vec<Pod>,
    controllers: Vec<Controller>,
}
impl Snapshot {
    fn converged(&self) -> Result<bool> {
        if !self.cr.desired(&self.pods)? || !self.pods.iter().all(Pod::ready) {
            return Ok(false);
        }
        let mut names = HashSet::new();
        for controller in &self.controllers {
            let status = &controller.status;
            if !names.insert(controller.metadata.name.as_str())
                || controller.metadata.deletion_timestamp.is_some()
                || controller
                    .metadata
                    .generation
                    .is_none_or(|g| status.observed_generation < g)
                || status.replicas != Some(controller.spec.replicas)
                || status.updated_replicas != controller.spec.replicas
                || status.ready_replicas != controller.spec.replicas
                || !matches!(controller.kind.as_str(), "Deployment" | "StatefulSet")
                || (controller.kind == "StatefulSet"
                    && (status
                        .current_revision
                        .as_ref()
                        .is_none_or(String::is_empty)
                        || status.current_revision != status.update_revision))
            {
                return Ok(false);
            }
        }
        for (role, desired) in self.cr.roles() {
            let name = format!("telemetry-{role}");
            let kind = if role == "datanode" {
                "StatefulSet"
            } else {
                "Deployment"
            };
            if !self.controllers.iter().any(|c| {
                c.metadata.name == name && c.kind == kind && c.spec.replicas == desired.replicas
            }) || self.cr.status.role(role).ready_replicas != desired.replicas
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub fn evaluate(mode: &str, input: Value) -> Result<bool> {
    match mode {
        "ready" => Ok(serde_json::from_value::<Pod>(input)?.ready()),
        "desired" => {
            let snapshot: Snapshot = serde_json::from_value(input)?;
            snapshot.cr.desired(&snapshot.pods)
        }
        "converged" => serde_json::from_value::<Snapshot>(input)?.converged(),
        _ => Err("unknown operator state guard".into()),
    }
}
