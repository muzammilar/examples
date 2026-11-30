//! Admit SeaweedFS lab lifecycle observations from Docker inspect.
use super::{invalid, io};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const PROJECT_LABEL: &str = "com.docker.compose.project";
const SERVICE_LABEL: &str = "com.docker.compose.service";
const WORKDIR_LABEL: &str = "com.docker.compose.project.working_dir";
const VOLUME_LABEL: &str = "com.docker.compose.volume";
const ONE_OFF: &str = "com.docker.compose.oneoff";
const ANONYMOUS: &str = "com.docker.volume.anonymous";
const ROLES: [&str; 22] = [
    "master0", "master1", "master2", "etcd0", "etcd1", "etcd2", "volume0", "volume1", "volume2",
    "volume3", "volume4", "volume5", "volume6", "volume7", "volume8", "filer0", "filer1", "filer2",
    "s3api0", "s3api1", "s3api2", "s3",
];

type Labels = BTreeMap<String, String>;
type Roster = BTreeMap<String, Container>;
type Births = BTreeMap<String, String>;

#[derive(Deserialize)]
struct Owner {
    project: String,
    checkout: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    labels: Labels,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Health {
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    status: String,
    running: bool,
    paused: bool,
    restarting: bool,
    #[serde(rename = "OOMKilled")]
    oom_killed: bool,
    dead: bool,
    pid: u32,
    exit_code: u32,
    started_at: String,
    finished_at: String,
    health: Option<Health>,
}

impl State {
    fn live(&self) -> bool {
        self.running
            && self.status == "running"
            && self.pid > 0
            && !self.paused
            && !self.restarting
            && !self.dead
            && !self.oom_killed
    }

    fn healthy(&self) -> bool {
        self.live()
            && self
                .health
                .as_ref()
                .is_some_and(|health| health.status == "healthy")
    }

    fn stopped(&self) -> bool {
        !self.running
            && self.status == "exited"
            && self.pid == 0
            && !self.paused
            && !self.restarting
            && !self.dead
            && !self.oom_killed
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    name: Option<String>,
    destination: String,
    #[serde(rename = "RW")]
    rw: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    config: Config,
    state: State,
    restart_count: u64,
    mounts: Vec<Mount>,
}

impl Container {
    fn validate(&self, owner: &Owner, role: &str) -> io::Result<()> {
        let labels = &self.config.labels;
        if !full_id(&self.id)
            || labels.get(PROJECT_LABEL) != Some(&owner.project)
            || labels.get(WORKDIR_LABEL) != Some(&owner.checkout)
            || labels.get(SERVICE_LABEL).map(String::as_str) != Some(role)
            || labels.get(ONE_OFF).map(String::as_str) != Some("False")
        {
            return Err(invalid(format!(
                "foreign or invalid Compose service: {role}"
            )));
        }
        Ok(())
    }

    fn data(&self, project: &str, role: &str) -> io::Result<Option<&str>> {
        let mut entries = self
            .mounts
            .iter()
            .filter(|mount| mount.kind == "volume" || mount.destination == "/data");
        let mount = entries.next();
        if role == "s3" && mount.is_none() {
            return Ok(None);
        }
        let name = mount
            .filter(|m| m.kind == "volume" && m.destination == "/data" && m.rw)
            .and_then(|m| m.name.as_deref());
        if role != "s3"
            && entries.next().is_none()
            && name.is_some_and(|name| {
                if anonymous_role(role) {
                    full_id(name)
                } else {
                    name == format!("{project}_{role}")
                }
            })
        {
            return Ok(name);
        }
        Err(invalid(format!("wrong /data volume binding for {role}")))
    }

    fn same_incarnation(&self, other: &Self) -> bool {
        self.id == other.id
            && self.restart_count == other.restart_count
            && self.state.started_at == other.state.started_at
    }
}

fn full_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn anonymous_role(role: &str) -> bool {
    role.starts_with("filer") || role.starts_with("s3api")
}

fn time(value: &str) -> io::Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).map_err(io::Error::other)
}

fn mounts<'a>(owner: &Owner, roster: &'a Roster) -> io::Result<BTreeMap<&'a str, &'a str>> {
    if roster.len() != ROLES.len() {
        return Err(invalid("incomplete infrastructure inventory"));
    }
    let mut ids = BTreeSet::new();
    let mut volumes = BTreeMap::new();
    for role in ROLES {
        let container = roster
            .get(role)
            .ok_or_else(|| invalid("incomplete infrastructure inventory"))?;
        container.validate(owner, role)?;
        if !ids.insert(&container.id) {
            return Err(invalid("duplicate container identity"));
        }
        if let Some(volume) = container.data(&owner.project, role)?
            && volumes.insert(volume, role).is_some()
        {
            return Err(invalid("multiple members share one data volume"));
        }
    }
    Ok(volumes)
}

fn inventory(owner: &Owner, containers: Vec<Value>) -> io::Result<Value> {
    let mut raw = BTreeMap::new();
    let mut roster = Roster::new();
    for container in containers {
        let role = container["Config"]["Labels"][SERVICE_LABEL]
            .as_str()
            .ok_or_else(|| invalid("missing Compose service label"))?;
        if matches!(role, "tools" | "multipart-workload") {
            continue;
        }
        if !ROLES.contains(&role) || roster.contains_key(role) {
            return Err(invalid(format!("foreign or duplicate service: {role}")));
        }
        let role = role.to_owned();
        roster.insert(
            role.clone(),
            serde_json::from_value(container.clone()).map_err(io::Error::other)?,
        );
        raw.insert(role, container);
    }
    mounts(owner, &roster)?;
    Ok(json!(raw))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    name: String,
    created_at: String,
    driver: String,
    scope: String,
    labels: Labels,
}

impl Volume {
    fn validate(&self, project: &str, role: &str) -> io::Result<()> {
        let project_label = self.labels.get(PROJECT_LABEL).map(String::as_str);
        let volume_label = self.labels.get(VOLUME_LABEL).map(String::as_str);
        let anonymous = self.labels.contains_key(ANONYMOUS);
        let owned = if anonymous_role(role) {
            anonymous && project_label.is_none() && volume_label.is_none()
        } else {
            !anonymous && project_label == Some(project) && volume_label == Some(role)
        };
        if !owned || self.driver != "local" || self.scope != "local" {
            return Err(invalid(format!("foreign volume: {}", self.name)));
        }
        time(&self.created_at)?;
        Ok(())
    }
}

fn volume_births(
    owner: &Owner,
    containers: &Roster,
    inspection: Vec<Volume>,
) -> io::Result<Births> {
    let expected = mounts(owner, containers)?;
    let mut births = Births::new();
    for volume in inspection {
        let role = expected
            .get(volume.name.as_str())
            .ok_or_else(|| invalid("unexpected inspected volume"))?;
        volume.validate(&owner.project, role)?;
        if births.insert(volume.name, volume.created_at).is_some() {
            return Err(invalid("duplicate inspected volume"));
        }
    }
    if births.len() != expected.len() {
        return Err(invalid("incomplete volume inspection"));
    }
    Ok(births)
}

fn member<'a>(roster: &'a Roster, target: &str) -> io::Result<&'a Container> {
    roster
        .get(target)
        .ok_or_else(|| invalid("unknown fault target"))
}

fn healthy(roster: &Roster) -> io::Result<()> {
    if let Some((role, _)) = roster.iter().find(|(_, member)| !member.state.healthy()) {
        return Err(invalid(format!(
            "fixture has a stopped or unhealthy member: {role}"
        )));
    }
    Ok(())
}

fn survivors(owner: &Owner, before: &Roster, after: &Roster, target: &str) -> io::Result<()> {
    let old_volumes = mounts(owner, before)?;
    if old_volumes != mounts(owner, after)? {
        return Err(invalid("survivor or target volume bindings changed"));
    }
    member(before, target)?;
    for (role, old) in before.iter().filter(|(role, _)| *role != target) {
        let current = &after[role];
        if !old.state.live()
            || !current.state.live()
            || !old.same_incarnation(current)
            || old.state.pid != current.state.pid
        {
            return Err(invalid(format!("survivor restarted or stopped: {role}")));
        }
    }
    Ok(())
}

fn stopped(owner: &Owner, before: &Roster, target: &str, current: &Container) -> io::Result<()> {
    mounts(owner, before)?;
    let old = member(before, target)?;
    current.validate(owner, target)?;
    if !old.state.healthy()
        || !current.state.stopped()
        || current.state.exit_code != 137
        || !old.same_incarnation(current)
        || old.data(&owner.project, target)? != current.data(&owner.project, target)?
        || time(&current.state.finished_at)? <= time(&old.state.started_at)?
    {
        return Err(invalid(
            "SIGKILL did not stop the exact target with exit 137",
        ));
    }
    Ok(())
}

fn reopened(
    old: &Container,
    offline: &Container,
    current: &Container,
    retained: bool,
) -> io::Result<()> {
    if !current.state.healthy()
        || (current.id == old.id) != retained
        || current.restart_count != old.restart_count
        || time(&current.state.started_at)? <= time(&offline.state.finished_at)?
    {
        return Err(invalid(
            "expected a healthy process after the observed stop",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Fixture {
    project: String,
    volumes: Births,
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "kebab-case")]
enum Check {
    Inventory {
        containers: Vec<Value>,
    },
    VolumeNames {
        containers: Roster,
    },
    Births {
        containers: Roster,
        inspection: Vec<Volume>,
    },
    Fixture {
        containers: Roster,
        fixture: Fixture,
        births: Births,
    },
    Survivors {
        before: Roster,
        after: Roster,
        target: String,
    },
    Stopped {
        before: Roster,
        target: String,
        observation: Vec<Value>,
    },
    DiskRemove {
        before: Roster,
        target: String,
        stopped: Container,
        inspection: Vec<Volume>,
        fixture: Fixture,
        ids: Vec<String>,
    },
    Recovered {
        before: Roster,
        after: Roster,
        target: String,
        stopped: Container,
    },
    DiskReplaced {
        before: Roster,
        after: Roster,
        target: String,
        stopped: Container,
        fixture: Fixture,
        births: Births,
    },
    Offline {
        before: Roster,
        offline: Roster,
    },
    Reopened {
        before: Roster,
        offline: Roster,
        after: Roster,
    },
}

#[derive(Deserialize)]
struct Request {
    #[serde(flatten)]
    owner: Owner,
    #[serde(flatten)]
    check: Check,
}

fn same_fixture(project: &str, fixture: &Fixture, births: &Births) -> io::Result<()> {
    if fixture.project != project || &fixture.volumes != births {
        return Err(invalid(
            "fixture storage changed; preserve evidence and diagnose before proceeding",
        ));
    }
    Ok(())
}

fn disk_name(project: &str, target: &str) -> io::Result<String> {
    if !target.starts_with("volume") || !ROLES.contains(&target) {
        return Err(invalid("unknown data disk target"));
    }
    Ok(format!("{project}_{target}"))
}

fn offline(owner: &Owner, before: &Roster, after: &Roster) -> io::Result<()> {
    healthy(before)?;
    if mounts(owner, before)? != mounts(owner, after)? {
        return Err(invalid("full shutdown changed a volume binding"));
    }
    for (role, old) in before {
        let current = &after[role];
        if !current.state.stopped()
            || !old.same_incarnation(current)
            || time(&current.state.finished_at)? <= time(&old.state.started_at)?
        {
            return Err(invalid(format!(
                "full shutdown did not stop the original {role} process"
            )));
        }
    }
    Ok(())
}

pub(super) fn evaluate(request: Value) -> io::Result<Value> {
    let Request { owner, check } = serde_json::from_value(request).map_err(io::Error::other)?;
    let owner = &owner;
    let project = &owner.project;
    match check {
        Check::Inventory { containers } => return inventory(owner, containers),
        Check::VolumeNames { containers } => {
            return Ok(json!(
                mounts(owner, &containers)?.into_keys().collect::<Vec<_>>()
            ));
        }
        Check::Births {
            containers,
            inspection,
        } => return Ok(json!(volume_births(owner, &containers, inspection)?)),
        Check::Fixture {
            containers,
            fixture,
            births,
        } => {
            let names = mounts(owner, &containers)?;
            same_fixture(project, &fixture, &births)?;
            if names.keys().copied().ne(births.keys().map(String::as_str)) {
                return Err(invalid("fixture volume names differ from mounted volumes"));
            }
            healthy(&containers)?;
        }
        Check::Survivors {
            before,
            after,
            target,
        } => survivors(owner, &before, &after, &target)?,
        Check::Stopped {
            before,
            target,
            observation,
        } => {
            let [raw] = observation.as_slice() else {
                return Err(invalid("expected one stopped container observation"));
            };
            let current = serde_json::from_value(raw.clone()).map_err(io::Error::other)?;
            stopped(owner, &before, &target, &current)?;
            return Ok(raw.clone());
        }
        Check::DiskRemove {
            before,
            target,
            stopped: old,
            inspection,
            fixture,
            ids,
        } => {
            stopped(owner, &before, &target, &old)?;
            let name = disk_name(project, &target)?;
            let [volume] = inspection.as_slice() else {
                return Err(invalid("expected one disk observation"));
            };
            volume.validate(project, &target)?;
            if volume.name != name
                || fixture.project != *project
                || fixture.volumes.get(&name) != Some(&volume.created_at)
            {
                return Err(invalid("old disk differs from the exact fixture volume"));
            }
            let seen: BTreeSet<_> = ids.iter().map(String::as_str).collect();
            if seen.len() != ids.len()
                || !seen.iter().all(|id| full_id(id))
                || seen.contains(old.id.as_str())
                || before
                    .iter()
                    .any(|(role, c)| role != &target && !seen.contains(c.id.as_str()))
            {
                return Err(invalid(
                    "runtime listing did not fence only the old disk owner",
                ));
            }
        }
        Check::Recovered {
            before,
            after,
            target,
            stopped: old,
        } => {
            stopped(owner, &before, &target, &old)?;
            survivors(owner, &before, &after, &target)?;
            reopened(
                member(&before, &target)?,
                &old,
                member(&after, &target)?,
                true,
            )?;
        }
        Check::DiskReplaced {
            before,
            after,
            target,
            stopped: old,
            fixture,
            births,
        } => {
            stopped(owner, &before, &target, &old)?;
            survivors(owner, &before, &after, &target)?;
            reopened(
                member(&before, &target)?,
                &old,
                member(&after, &target)?,
                false,
            )?;
            let name = disk_name(project, &target)?;
            let previous = fixture
                .volumes
                .get(&name)
                .ok_or_else(|| invalid("missing original disk birth"))?;
            let new = births
                .get(&name)
                .ok_or_else(|| invalid("missing replacement disk birth"))?;
            if fixture.project != *project
                || time(new)? <= time(previous)?
                || births.len() != fixture.volumes.len()
                || fixture
                    .volumes
                    .iter()
                    .any(|(key, value)| key != &name && births.get(key) != Some(value))
                || mounts(owner, &after)?
                    .keys()
                    .copied()
                    .ne(births.keys().map(String::as_str))
            {
                return Err(invalid(
                    "only the selected disk may have a new volume birth",
                ));
            }
        }
        Check::Offline {
            before,
            offline: rows,
        } => offline(owner, &before, &rows)?,
        Check::Reopened {
            before,
            offline: rows,
            after,
        } => {
            offline(owner, &before, &rows)?;
            if mounts(owner, &before)? != mounts(owner, &after)? {
                return Err(invalid("full restart changed a volume binding"));
            }
            for (role, old) in &before {
                reopened(old, &rows[role], &after[role], true)?;
            }
        }
    }
    Ok(json!(true))
}
