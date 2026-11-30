use serde_json::Value;
use std::{
    collections::BTreeSet,
    env,
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const MARKER: &str = "cleanup.json";
const OWNER: &str = "owner.json";
const OWNER_PENDING: &str = ".owner.pending";
const PENDING: &str = ".archive-pending";
const PLAN: &str = "inventory.json";
const PLAN_TMP: &str = "inventory.tmp";
const PAYLOAD: &str = "payload";
const ARCHIVE_PREFIX: &str = "archive-";
const GENERATED_CONFIG: &str = "support-generated-config";
const MARKER_LIMIT: u64 = 64 * 1024;
const PLAN_LIMIT: u64 = 1024 * 1024;

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn directory_exists(path: &Path) -> io::Result<bool> {
    match metadata(path)? {
        Some(meta) if meta.is_dir() => Ok(true),
        None => Ok(false),
        Some(_) => Err(io::Error::other(format!(
            "Expected an owned directory: {}",
            path.display()
        ))),
    }
}

fn read_json(path: &Path, limit: u64) -> io::Result<Option<Value>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::other(format!(
            "Expected a small regular file: {}",
            path.display()
        )));
    }
    let mut data = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::other(
            "Archive metadata file grew while being read",
        ));
    }
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(io::Error::other)
}

#[derive(PartialEq, Eq)]
struct EvidenceOwner {
    project: String,
    daemon_id: String,
}

fn read_binding(value: &Value) -> io::Result<Option<EvidenceOwner>> {
    match (value.get("compose_project"), value.get("docker_daemon_id")) {
        (None, None) => Ok(None),
        (Some(Value::String(project)), Some(Value::String(daemon_id)))
            if [project, daemon_id]
                .iter()
                .all(|value| !value.is_empty() && !value.chars().any(char::is_whitespace)) =>
        {
            Ok(Some(EvidenceOwner {
                project: project.clone(),
                daemon_id: daemon_id.clone(),
            }))
        }
        _ => Err(io::Error::other(
            "Evidence marker has invalid ownership fields",
        )),
    }
}

fn evidence_owner(path: &Path) -> io::Result<Option<EvidenceOwner>> {
    let Some(value) = read_json(path, MARKER_LIMIT)? else {
        return Ok(None);
    };
    read_binding(&value)?
        .map(Some)
        .ok_or_else(|| io::Error::other("Results owner is missing its identity"))
}

fn pending_evidence_owner(path: &Path) -> io::Result<Option<EvidenceOwner>> {
    match evidence_owner(path) {
        Err(error)
            if error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<serde_json::Error>())
                .is_some_and(|parse| parse.is_eof() || parse.is_syntax()) =>
        {
            Ok(None)
        }
        result => result,
    }
}

struct CleanupMarker {
    owner: Option<EvidenceOwner>,
}

fn cleanup_marker(path: &Path) -> io::Result<Option<CleanupMarker>> {
    let Some(cleanup) = read_json(path, MARKER_LIMIT)? else {
        return Ok(None);
    };
    let proved = [
        "workload_dropped",
        "workload_tables_dropped",
        "greptime_tables_dropped",
    ]
    .iter()
    .any(|key| cleanup.get(*key).and_then(Value::as_bool) == Some(true));
    if !proved {
        return Err(io::Error::other(
            "Cleanup marker does not prove workload removal",
        ));
    }
    let owner = read_binding(&cleanup)?;
    if owner.is_some()
        && (cleanup
            .get("greptime_tables_dropped")
            .and_then(Value::as_bool)
            != Some(true)
            || cleanup
                .get("victoria_series_deleted")
                .and_then(Value::as_bool)
                != Some(true)
            || !cleanup
                .get("victorialogs_task_completed")
                .and_then(Value::as_str)
                .is_some_and(|task| !task.trim().is_empty()))
    {
        return Err(io::Error::other(
            "Owned cleanup marker does not prove all three backends were cleaned",
        ));
    }
    Ok(Some(CleanupMarker { owner }))
}

fn runtime_query(program: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let result = Command::new(program).args(args).output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{} {args:?} failed ({}): {}",
            program.display(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(result.stdout)
}

fn verify_evidence_owner(
    owner: &EvidenceOwner,
    selected_project: &str,
    docker: &Path,
) -> io::Result<()> {
    if owner.project != selected_project {
        return Err(io::Error::other(
            "Evidence belongs to a different Compose project",
        ));
    }
    let actual = runtime_query(docker, &["info", "--format", "{{.ID}}"])?;
    let actual = std::str::from_utf8(&actual).map_err(io::Error::other)?;
    if owner.daemon_id != actual.trim() {
        return Err(io::Error::other(
            "Evidence belongs to a different Docker daemon",
        ));
    }
    Ok(())
}

fn project_has_state(docker: &Path, root: &Path, project: &str) -> io::Result<bool> {
    let project_label = format!("label=com.docker.compose.project={project}");
    let root = root.canonicalize()?;
    let directory = root
        .to_str()
        .ok_or_else(|| io::Error::other("Compose project directory must be valid UTF-8"))?;
    let directory_label = format!("label=com.docker.compose.project.working_dir={directory}");
    for args in [
        ["ps", "-aq", "--filter", &project_label].as_slice(),
        ["volume", "ls", "-q", "--filter", &project_label].as_slice(),
        ["ps", "-aq", "--filter", &directory_label].as_slice(),
    ] {
        if runtime_query(docker, args)?
            .iter()
            .any(|byte| !byte.is_ascii_whitespace())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn evidence_names(path: &Path, is_results: bool) -> io::Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| {
            io::Error::other(format!(
                "Evidence name must be valid UTF-8: {}",
                entry.path().display()
            ))
        })?;
        if is_results && (name == PENDING || name.starts_with(ARCHIVE_PREFIX)) {
            continue;
        }
        let kind = entry.file_type()?;
        if !(kind.is_file() || kind.is_dir()) {
            return Err(io::Error::other(format!(
                "Expected ordinary evidence file or directory: {}",
                entry.path().display()
            )));
        }
        names.insert(name);
    }
    Ok(names)
}

struct Inventory {
    target: String,
    project: String,
    names: BTreeSet<String>,
    cluster: Option<String>,
    generated_config: bool,
}

fn read_inventory(pending: &Path) -> io::Result<Option<Inventory>> {
    let Some(value) = read_json(&pending.join(PLAN), PLAN_LIMIT)? else {
        return Ok(None);
    };
    let (target, project, names, cluster, generated_config) = match value.as_array() {
        Some(fields) if fields.len() == 3 => {
            let (target, project, names) =
                serde_json::from_value(value).map_err(io::Error::other)?;
            (target, project, names, None, false)
        }
        _ => serde_json::from_value(value).map_err(io::Error::other)?,
    };
    let target: String = target;
    let names: BTreeSet<String> = names;
    let valid_target = target
        .strip_prefix(ARCHIVE_PREFIX)
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    if !valid_target
        || !names.contains(MARKER)
        || generated_config && (cluster.is_none() || !names.contains(GENERATED_CONFIG))
        || names.iter().any(|name| {
            Path::new(name).file_name() != Some(OsStr::new(name))
                || name == PENDING
                || name.starts_with(ARCHIVE_PREFIX)
        })
    {
        return Err(io::Error::other("Invalid pending archive inventory"));
    }
    Ok(Some(Inventory {
        target,
        project,
        names,
        cluster,
        generated_config,
    }))
}

fn reserve_inventory(
    pending: &Path,
    project: &str,
    names: BTreeSet<String>,
    cluster: Option<&str>,
    generated_config: bool,
) -> io::Result<Inventory> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let inventory = Inventory {
        target: format!("{ARCHIVE_PREFIX}{timestamp}"),
        project: project.to_owned(),
        names,
        cluster: cluster.map(str::to_owned),
        generated_config,
    };
    let body = if cluster.is_some() {
        serde_json::to_vec(&(
            &inventory.target,
            &inventory.project,
            &inventory.names,
            &inventory.cluster,
            inventory.generated_config,
        ))
    } else {
        serde_json::to_vec(&(&inventory.target, &inventory.project, &inventory.names))
    }
    .map_err(io::Error::other)?;
    if body.len() as u64 > PLAN_LIMIT {
        return Err(io::Error::other("Archive inventory exceeds 1 MiB"));
    }
    let temporary = pending.join(PLAN_TMP);
    if let Some(meta) = metadata(&temporary)? {
        if !meta.is_file() {
            return Err(io::Error::other("Expected regular temporary inventory"));
        }
        fs::remove_file(&temporary)?;
    }
    File::create_new(&temporary)?.write_all(&body)?;
    fs::rename(temporary, pending.join(PLAN))?;
    Ok(inventory)
}

fn archive(
    root: &Path,
    project: &str,
    cluster: Option<&str>,
    docker: &Path,
    check_only: bool,
) -> io::Result<Option<PathBuf>> {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !project.bytes().next().is_some_and(alphanumeric)
        || !project
            .bytes()
            .all(|b| alphanumeric(b) || b == b'-' || b == b'_')
    {
        return Err(io::Error::other("Expected a valid Compose project name"));
    }

    let results = root.join("results");
    if !directory_exists(&results)? {
        return Ok(None);
    }
    let pending = results.join(PENDING);
    let has_pending = directory_exists(&pending)?;
    let payload = pending.join(PAYLOAD);
    let inventory = read_inventory(&pending)?;
    if inventory.as_ref().is_some_and(|inventory| {
        inventory.project != project || inventory.cluster.as_deref() != cluster
    }) {
        return Err(io::Error::other(
            "Resume the pending archive with its original Compose project name and kind cluster",
        ));
    }
    let has_payload = directory_exists(&payload)?;
    if has_pending {
        for entry in fs::read_dir(&pending)? {
            let name = entry?.file_name();
            if (inventory.is_some() && name != PLAN && name != PAYLOAD)
                || (inventory.is_none() && name != PLAN_TMP)
            {
                return Err(io::Error::other("Unexpected file in pending archive"));
            }
        }
    }
    let mut locations = vec![results.clone()];
    if has_payload {
        locations.push(payload.clone());
    }
    if let Some(inventory) = &inventory {
        let destination = results.join(&inventory.target);
        if directory_exists(&destination)? {
            locations.push(destination);
        }
    }
    let mut owners = Vec::new();
    let mut markers = Vec::new();
    for location in &locations {
        owners.extend(evidence_owner(&location.join(OWNER))?);
        markers.extend(cleanup_marker(&location.join(MARKER))?);
    }
    if owners.len() > 1 || markers.len() > 1 {
        return Err(io::Error::other(
            "Ambiguous evidence ownership during archive",
        ));
    }
    let owner = owners.first();
    if owner.is_some()
        && markers
            .first()
            .is_some_and(|marker| marker.owner.as_ref() != owner)
    {
        return Err(io::Error::other(
            "Cleanup marker differs from the results owner",
        ));
    }
    let initializer = results.join(OWNER_PENDING);
    let pending_owner = if metadata(&initializer)?.is_some() {
        if owner.is_some() || !markers.is_empty() || has_pending {
            return Err(io::Error::other(
                "Results owner initialization conflicts with existing evidence",
            ));
        }
        pending_evidence_owner(&initializer)?
    } else {
        None
    };
    let selected_owner = owner.or_else(|| markers.first().and_then(|marker| marker.owner.as_ref()));
    if let Some(owner) = selected_owner.or(pending_owner.as_ref()) {
        verify_evidence_owner(owner, project, docker)?;
    }
    if markers.is_empty() {
        if inventory.is_none() {
            if has_pending && !check_only {
                // An empty pending directory can remain after removing the published plan.
                fs::remove_dir(&pending)?;
            }
            return Ok(None);
        }
        return Err(io::Error::other(
            "Expected one cleanup marker for the archive",
        ));
    }
    if check_only {
        return Ok(None);
    }
    let compose_directory = if cluster.is_some() {
        root.join("dependencies")
    } else {
        root.to_owned()
    };
    let has_state = project_has_state(docker, &compose_directory, project)?
        || match cluster {
            Some(cluster) => {
                let names = runtime_query(Path::new("kind"), &["get", "clusters"])?;
                std::str::from_utf8(&names)
                    .map_err(io::Error::other)?
                    .split_whitespace()
                    .any(|name| name == cluster)
            }
            None => false,
        };
    if has_state {
        if has_pending {
            return Err(io::Error::other(
                "Cannot resume a pending archive while the Compose project or kind cluster has state",
            ));
        }
        return Ok(None);
    }

    let config = root.join("config");
    let generated = config.join("generated");
    let has_generated =
        cluster.is_some() && directory_exists(&config)? && directory_exists(&generated)?;
    let mut active = evidence_names(&results, true)?;
    if let Some(plan) = &inventory
        && ((!plan.generated_config && has_generated)
            || (plan.generated_config && active.contains(GENERATED_CONFIG)))
    {
        return Err(io::Error::other(
            "Generated support config differs from its pending inventory",
        ));
    }
    if has_generated && !active.insert(GENERATED_CONFIG.to_owned()) {
        return Err(io::Error::other(
            "Results already contain a support-generated-config entry",
        ));
    }
    let Inventory {
        target,
        names: expected,
        ..
    } = match inventory {
        Some(inventory) => inventory,
        None => {
            if !has_pending {
                fs::create_dir(&pending)?;
            }
            reserve_inventory(&pending, project, active.clone(), cluster, has_generated)?
        }
    };
    let destination = results.join(target);
    if directory_exists(&destination)? {
        if has_payload || !active.is_empty() || evidence_names(&destination, false)? != expected {
            return Err(io::Error::other(
                "Published archive differs from its pending inventory",
            ));
        }
    } else {
        let staged = if has_payload {
            evidence_names(&payload, false)?
        } else {
            BTreeSet::new()
        };
        if !active.is_disjoint(&staged) || !active.union(&staged).eq(expected.iter()) {
            return Err(io::Error::other(
                "Evidence differs from its pending inventory",
            ));
        }
        if !has_payload {
            fs::create_dir(&payload)?;
        }
        for name in active
            .iter()
            .filter(|name| name.as_str() != MARKER)
            .chain(active.get(MARKER))
        {
            let source = if has_generated && name == GENERATED_CONFIG {
                generated.clone()
            } else {
                results.join(name)
            };
            fs::rename(source, payload.join(name))?;
        }
        if !evidence_names(&results, true)?.is_empty()
            || evidence_names(&payload, false)? != expected
            || (cluster.is_some() && directory_exists(&config)? && directory_exists(&generated)?)
        {
            return Err(io::Error::other(
                "Evidence changed while staging the pending archive",
            ));
        }
        fs::rename(payload, &destination)?;
    }
    fs::remove_file(pending.join(PLAN))?;
    fs::remove_dir(pending)?;
    Ok(Some(destination))
}

fn main() -> io::Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let (project, cluster, check_only) = match args.as_slice() {
        [project] => (project, None, false),
        [flag, project] if flag == "--check-owner" => (project, None, true),
        [flag, cluster, project] if flag == "--kind" && !cluster.is_empty() => {
            (project, Some(cluster.as_str()), false)
        }
        _ => {
            return Err(io::Error::other(
                "Usage: archive-lifecycle [--check-owner | --kind CLUSTER] COMPOSE_PROJECT_NAME",
            ));
        }
    };
    if let Some(destination) = archive(
        Path::new("."),
        project,
        cluster,
        Path::new("docker"),
        check_only,
    )? {
        println!(
            "Previous completed lifecycle evidence preserved in {}",
            destination
                .strip_prefix(".")
                .unwrap_or(&destination)
                .display()
        );
    }
    Ok(())
}
