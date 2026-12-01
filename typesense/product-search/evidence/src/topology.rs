use crate::{Result, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const PROJECT: &str = "typesense-product-search";
const SERVICES: [&str; 9] = [
    "ts1", "ts2", "ts3", "ts4", "ts5", "ts6", "ts7", "ts8", "ts9",
];

struct Scope<'a> {
    roles: &'static [&'static str],
    checkout: &'a str,
}

#[derive(Deserialize)]
struct Labels {
    #[serde(rename = "com.docker.compose.project")]
    project: String,
    #[serde(rename = "com.docker.compose.service")]
    service: Option<String>,
    #[serde(rename = "com.docker.compose.oneoff")]
    one_off: Option<String>,
    #[serde(rename = "com.docker.compose.project.working_dir")]
    working_dir: Option<String>,
    #[serde(rename = "com.docker.compose.volume")]
    volume: Option<String>,
    #[serde(rename = "examples.replacement")]
    replacement: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    labels: Labels,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    running: bool,
    pid: u64,
    started_at: String,
    exit_code: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    r#type: String,
    destination: String,
    name: Option<String>,
    #[serde(rename = "RW")]
    writable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    image: String,
    restart_count: u64,
    state: State,
    config: Config,
    mounts: Vec<Mount>,
}

impl Container {
    fn role(&self, scope: &Scope<'_>) -> Result<&str> {
        let labels = &self.config.labels;
        let role = labels.service.as_deref().unwrap_or_default();
        if labels.working_dir.as_deref() != Some(scope.checkout) {
            return Err(
                invalid("Typesense container lacks the exact checkout working_dir label").into(),
            );
        }
        if labels.project != PROJECT
            || labels.one_off.as_deref() != Some("False")
            || !scope.roles.contains(&role)
            || !hex_id(&self.id, 64)
            || !self
                .image
                .strip_prefix("sha256:")
                .is_some_and(|id| hex_id(id, 64))
            || self.state.started_at.is_empty()
            || (self.state.running && self.state.pid == 0)
        {
            return Err(invalid("foreign or invalid Typesense container identity").into());
        }
        let volume = format!("{PROJECT}_{role}");
        let mut data = self
            .mounts
            .iter()
            .filter(|mount| mount.destination == "/data");
        if !data.next().is_some_and(|mount| {
            mount.r#type == "volume" && mount.name.as_ref() == Some(&volume) && mount.writable
        }) || data.next().is_some()
            || self
                .mounts
                .iter()
                .any(|mount| mount.r#type == "volume" && mount.destination != "/data")
        {
            return Err(
                invalid(format!("{role} does not mount its exact owned data volume")).into(),
            );
        }
        Ok(role)
    }

    fn incarnation(&self) -> (&str, &str, &str, u64) {
        (
            &self.id,
            &self.image,
            &self.state.started_at,
            self.restart_count,
        )
    }
}

fn hex_id(value: &str, size: usize) -> bool {
    value.len() == size && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

type Fleet = BTreeMap<String, Container>;

#[derive(Deserialize)]
struct Fixture {
    id: String,
    project: String,
    mode: String,
    stage: String,
    volumes: BTreeMap<String, String>,
    server_images: BTreeMap<String, String>,
    corpus_sha256: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Infrastructure {
    project: String,
    mode: String,
    removed: bool,
    volumes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct FixtureInspection {
    stage: String,
    fixture: Fixture,
    infrastructure: Option<Infrastructure>,
    containers: Fleet,
    volumes: BTreeMap<String, String>,
    corpus_sha256: BTreeMap<String, String>,
    prior_faults: bool,
}

fn verify_fixture(inspection: &FixtureInspection, mode: &str, scope: &Scope<'_>) -> Result<()> {
    fleet(&inspection.containers, scope)?;
    let fixture = &inspection.fixture;
    if !hex_id(&fixture.id, 32)
        || fixture.project != PROJECT
        || fixture.mode != mode
        || fixture.stage != inspection.stage
        || inspection.volumes.len() != scope.roles.len()
        || !scope.roles.iter().all(|role| {
            inspection
                .volumes
                .get(&format!("{PROJECT}_{role}"))
                .is_some_and(|created| !created.is_empty())
        })
        || fixture.volumes != inspection.volumes
    {
        return Err(invalid(
            "unready/foreign fixture or changed data disks; preserve and diagnose",
        )
        .into());
    }
    match inspection.stage.as_str() {
        "ready" => {
            if !inspection.infrastructure.as_ref().is_some_and(|infra| {
                infra.project == PROJECT
                    && infra.mode == mode
                    && !infra.removed
                    && infra.volumes == inspection.volumes
            }) {
                return Err(invalid("fixture has no matching live infrastructure").into());
            }
        }
        "initializing" if !inspection.prior_faults => (),
        _ => {
            return Err(
                invalid("bootstrap recovery requires an unexercised initializing fixture").into(),
            );
        }
    }
    if fixture.corpus_sha256.is_empty()
        || !fixture.corpus_sha256.values().all(|hash| hex_id(hash, 64))
        || fixture.corpus_sha256 != inspection.corpus_sha256
    {
        return Err(invalid("corpus changed after fixture binding").into());
    }
    if fixture.server_images.len() != scope.roles.len()
        || inspection
            .containers
            .iter()
            .any(|(role, container)| fixture.server_images.get(role) != Some(&container.image))
    {
        return Err(invalid("native server image changed outside a declared upgrade").into());
    }
    Ok(())
}

fn fleet(members: &Fleet, scope: &Scope<'_>) -> Result<()> {
    let mut ids = BTreeSet::new();
    if members.len() != scope.roles.len() {
        return Err(invalid("incomplete Typesense infrastructure").into());
    }
    for (name, member) in members {
        if member.role(scope)? != name || !ids.insert(&member.id) {
            return Err(invalid("duplicate or incorrectly bound Typesense container").into());
        }
    }
    Ok(())
}

fn inventory(candidates: &[Container], listed: &[String], scope: &Scope<'_>) -> Result<Value> {
    if candidates.len() != scope.roles.len() || listed.len() != scope.roles.len() {
        return Err(invalid("incomplete or additional Typesense infrastructure").into());
    }
    let mut listings = BTreeSet::new();
    let mut indices = BTreeMap::new();
    for (index, member) in candidates.iter().enumerate() {
        let role = member.role(scope)?;
        let mut matches = listed.iter().filter(|entry| {
            (hex_id(entry, 12) || hex_id(entry, 64)) && member.id.starts_with(entry.as_str())
        });
        if let Some(listing) = matches.next()
            && matches.next().is_none()
            && listings.insert(listing)
            && indices.insert(role, index).is_none()
        {
            continue;
        }
        return Err(invalid("duplicate or incorrectly bound Typesense inventory").into());
    }
    Ok(json!(indices))
}

fn transition(
    before: &Fleet,
    after: &Fleet,
    scope: &Scope<'_>,
    target: Option<&str>,
    case: Transition,
) -> Result<()> {
    fleet(before, scope)?;
    fleet(after, scope)?;
    if target.is_some_and(|role| !scope.roles.contains(&role)) {
        return Err(invalid("process transition target lies outside this topology").into());
    }
    for &role in scope.roles {
        let old = &before[role];
        let new = &after[role];
        let selected = target.is_none_or(|name| name == role);
        match case {
            Transition::Survivors if target == Some(role) => {}
            Transition::Stopped if selected => {
                if !old.state.running
                    || old.incarnation() != new.incarnation()
                    || new.state.running
                    || new.state.pid != 0
                {
                    return Err(invalid(format!(
                        "expected the stopped retained process for {role}"
                    ))
                    .into());
                }
            }
            Transition::Restarted | Transition::Replaced if selected => {
                let same_container = old.id == new.id;
                if !old.state.running
                    || !new.state.running
                    || old.image != new.image
                    || old.state.started_at == new.state.started_at
                    || same_container != (case == Transition::Restarted)
                {
                    return Err(
                        invalid(format!("unproved native recovery transition for {role}")).into(),
                    );
                }
            }
            _ if !old.state.running
                || !new.state.running
                || old.incarnation() != new.incarnation()
                || old.state.pid != new.state.pid =>
            {
                return Err(invalid(format!(
                    "unrelated native process restarted/stopped: {role}"
                ))
                .into());
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Transition {
    Survivors,
    Stopped,
    Restarted,
    Replaced,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    name: String,
    created_at: String,
    labels: Labels,
}

impl Volume {
    fn validate(&self, role: &str) -> Result<()> {
        if self.name != format!("{PROJECT}_{role}")
            || self.created_at.is_empty()
            || self.labels.project != PROJECT
            || self.labels.volume.as_deref() != Some(role)
        {
            return Err(invalid(format!("volume identity/ownership differs for {role}")).into());
        }
        Ok(())
    }

    fn identity(&self) -> Value {
        json!({"name": self.name, "created": self.created_at})
    }
}

fn volume_set(members: &Fleet, volumes: &[Volume], scope: &Scope<'_>) -> Result<Value> {
    fleet(members, scope)?;
    let mut result = BTreeMap::new();
    for volume in volumes {
        let role = volume.labels.volume.as_deref().unwrap_or_default();
        if !scope.roles.contains(&role) || result.insert(&volume.name, &volume.created_at).is_some()
        {
            return Err(invalid("foreign or duplicate Typesense volume inspection").into());
        }
        volume.validate(role)?;
    }
    if result.len() != scope.roles.len() {
        return Err(invalid("incomplete Typesense volume inspection").into());
    }
    Ok(json!(result))
}

#[derive(Deserialize)]
struct PreviousVolume {
    name: String,
    created: String,
}

#[derive(Deserialize)]
struct Replacement {
    target: String,
    old_volume: PreviousVolume,
    old_container: String,
    replacement_id: String,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum RaftRole {
    Leader,
    Follower,
}

#[derive(Deserialize)]
struct Peer {
    shard: usize,
    state: RaftRole,
    committed_index: u64,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Fault {
    Leader,
    Follower,
    Disk,
    Rebuilt,
}

fn target(
    peers: &BTreeMap<String, Peer>,
    expected: &[&str],
    kind: Fault,
    shard: usize,
    replacements: &BTreeMap<String, String>,
) -> Result<Value> {
    if expected.len() == 1 || shard >= expected.len() / 3 || peers.len() != expected.len() {
        return Err(invalid("native fault snapshot does not cover the replicated topology").into());
    }
    let mut chosen = None;
    for (group, services) in expected.as_chunks::<3>().0.iter().enumerate() {
        let mut leaders = 0;
        for &role in services {
            let peer = peers
                .get(&format!("http://{role}:8108"))
                .ok_or_else(|| invalid("native endpoint is missing from the exact topology"))?;
            if peer.shard != group || peer.committed_index == 0 {
                return Err(invalid("native endpoint is not bound to its shard").into());
            }
            leaders += usize::from(peer.state == RaftRole::Leader);
            if group == shard && (kind == Fault::Leader) == (peer.state == RaftRole::Leader) {
                chosen = Some(role);
            }
        }
        if leaders != 1 {
            return Err(invalid("native group does not have exactly one leader").into());
        }
    }
    if kind == Fault::Rebuilt {
        let role = replacements.get(&shard.to_string()).ok_or_else(|| {
            invalid("rebuilt-member crash requires a completed replacement for this shard")
        })?;
        if !expected[shard * 3..shard * 3 + 3].contains(&role.as_str()) {
            return Err(invalid("rebuilt member belongs to another shard or topology").into());
        }
        return Ok(json!(role));
    }
    Ok(json!(
        chosen.ok_or_else(|| invalid("native role selection failed"))?
    ))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
enum Request {
    Inventory {
        containers: Vec<Container>,
        listed: Vec<String>,
    },
    Transition {
        before: Fleet,
        after: Fleet,
        target: Option<String>,
        case: Transition,
    },
    Killed {
        before: Container,
        inspected: Vec<Container>,
        target: String,
    },
    Volumes {
        containers: Fleet,
        inspected: Vec<Volume>,
    },
    DataVolume {
        container: Container,
        role: String,
        inspected: Vec<Volume>,
    },
    ReplacementVolume {
        plan: Replacement,
        role: String,
        shard: usize,
        before: Container,
        inspected: Vec<Volume>,
    },
    Target {
        peers: BTreeMap<String, Peer>,
        kind: Fault,
        shard: usize,
        replacements: BTreeMap<String, String>,
    },
    Fixture {
        inspection: FixtureInspection,
    },
}

pub fn evaluate(mode: &str, checkout: &str, request: &[u8]) -> Result<Value> {
    let root = Path::new(checkout);
    let physical = fs::canonicalize(root)?;
    if physical.as_os_str() != root.as_os_str() || !physical.is_dir() {
        return Err(invalid("topology requests require the canonical checkout directory").into());
    }
    let scope = Scope {
        checkout,
        roles: &SERVICES[..match mode {
            "single" => 1,
            "cluster" => 3,
            _ => 9,
        }],
    };
    match serde_json::from_slice(request)? {
        Request::Fixture { inspection } => {
            verify_fixture(&inspection, mode, &scope)?;
            Ok(Value::Null)
        }
        Request::Inventory { containers, listed } => inventory(&containers, &listed, &scope),
        Request::Transition {
            before,
            after,
            target,
            case,
        } => {
            transition(&before, &after, &scope, target.as_deref(), case)?;
            Ok(Value::Null)
        }
        Request::Killed {
            before,
            inspected,
            target,
        } => {
            let [after] = inspected.as_slice() else {
                return Err(invalid("expected one stopped Typesense container inspection").into());
            };
            if before.role(&scope)? != target
                || after.role(&scope)? != target
                || before.incarnation() != after.incarnation()
                || !before.state.running
                || after.state.running
                || after.state.pid != 0
                || after.state.exit_code != 137
            {
                return Err(invalid("the exact target did not exit with SIGKILL").into());
            }
            Ok(Value::Null)
        }
        Request::Volumes {
            containers,
            inspected,
        } => volume_set(&containers, &inspected, &scope),
        Request::DataVolume {
            container,
            role,
            inspected,
        } => {
            if container.role(&scope)? != role {
                return Err(
                    invalid("data volume does not belong to the requested container role").into(),
                );
            }
            let [volume] = inspected.as_slice() else {
                return Err(invalid("expected one Typesense volume inspection").into());
            };
            volume.validate(&role)?;
            Ok(volume.identity())
        }
        Request::ReplacementVolume {
            plan,
            role,
            shard,
            before,
            inspected,
        } => {
            let [volume] = inspected.as_slice() else {
                return Err(invalid("expected one replacement volume inspection").into());
            };
            volume.validate(&plan.target)?;
            if scope.roles.len() == 1
                || plan.target != role
                || before.role(&scope)? != role
                || plan.old_container != before.id
                || scope
                    .roles
                    .chunks(3)
                    .nth(shard)
                    .is_none_or(|roles| !roles.contains(&role.as_str()))
                || plan.old_volume.name != volume.name
                || plan.old_volume.created.is_empty()
                || plan.old_volume.created == volume.created_at
                || plan.replacement_id.is_empty()
                || volume.labels.replacement.as_ref() != Some(&plan.replacement_id)
            {
                return Err(invalid(
                    "replacement volume identity/ownership differs from the saved plan",
                )
                .into());
            }
            Ok(volume.identity())
        }
        Request::Target {
            peers,
            kind,
            shard,
            replacements,
        } => target(&peers, scope.roles, kind, shard, &replacements),
    }
}
