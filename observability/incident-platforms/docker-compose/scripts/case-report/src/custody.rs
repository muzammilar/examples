//! Read-only lifecycle custody. Native collection and all mutations stay Python.
use super::{Result, discover, field, invalid, live, parse, regular, text};
use chrono::DateTime;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Component, Path, PathBuf},
};
const WITNESSES: [&str; 5] = [
    "case.json",
    "fixture.json",
    "configuration.json",
    "requests.jsonl",
    "fenced.json",
];
const SERVICES: [&str; 2] = ["openobserve", "openobserve-sync"];
fn identifier(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn relative(root: &Path, value: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    if path.is_absolute()
        || path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(invalid("Invalid custody evidence reference"));
    }
    let full = root.join(path);
    for p in full.parent().into_iter().flat_map(Path::ancestors) {
        if !regular(p, true)? {
            return Err(invalid("Missing custody ancestry"));
        }
    }
    Ok(full)
}
fn data(path: &Path) -> Result<Value> {
    let (mut file, before) = live::open(path)?;
    if before.len() > 32 * 1024 * 1024 {
        return Err(invalid("Oversized custody metadata"));
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    live::stable(path, &before, false)?;
    if bytes.len() > 32 * 1024 * 1024 {
        return Err(invalid("Custody metadata grew"));
    }
    parse(path, &bytes)
}
fn hash_file(path: &Path) -> Result<String> {
    let (mut file, before) = live::open(path)?;
    let mut hash = Sha256::new();
    let mut chunk = [0u8; 65536];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        hash.update(&chunk[..count]);
    }
    live::stable(path, &before, false)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn registry(root: &Path) -> Result<Value> {
    let path = root.join("results/retired-cases.json");
    if !regular(&path, false)? {
        return Ok(json!({}));
    }
    let value = data(&path)?;
    if !value.is_object() {
        return Err(invalid("Invalid retirement registry"));
    }
    Ok(value)
}
struct Catalog<'a> {
    root: &'a Path,
    paths: BTreeMap<String, PathBuf>,
    hashes: Map<String, Value>,
    registry: Value,
}
impl<'a> Catalog<'a> {
    fn new(root: &'a Path) -> Result<Self> {
        let mut paths = BTreeMap::new();
        for path in discover(&root.join("results/cases"), &WITNESSES)? {
            paths.insert(
                path.strip_prefix(root)
                    .map_err(std::io::Error::other)?
                    .to_str()
                    .ok_or_else(|| invalid("Non-UTF8 custody path"))?
                    .to_owned(),
                path,
            );
        }
        Ok(Self {
            root,
            paths,
            hashes: Map::new(),
            registry: registry(root)?,
        })
    }
    fn hash(&mut self, name: &str) -> Result<String> {
        if let Some(value) = self.hashes.get(name) {
            return Ok(value.as_str().unwrap().to_owned());
        }
        let path = self
            .paths
            .get(name)
            .ok_or_else(|| invalid("Missing declared retirement witness"))?;
        let value = hash_file(path)?;
        self.hashes.insert(name.to_owned(), json!(value));
        Ok(value)
    }
    fn witnesses(&mut self) -> Result<Value> {
        let names: Vec<_> = self.paths.keys().cloned().collect();
        for name in names {
            self.hash(&name)?;
        }
        Ok(Value::Object(self.hashes.clone()))
    }
    fn retired(&mut self, case: &str) -> Result<bool> {
        let Some(reference) = self.registry.get(case).cloned() else {
            return Ok(false);
        };
        let path = relative(
            self.root,
            reference
                .as_str()
                .ok_or_else(|| invalid("Invalid retirement receipt reference"))?,
        )?;
        if path.parent() != Some(self.root.join("results/teardowns").as_path()) {
            return Err(invalid("Retirement receipt escaped teardown directory"));
        }
        let proof = data(&path)?;
        if proof["owned_resources_absent"] != true {
            return Err(invalid("Retired case lacks verified cleanup"));
        }
        let expected = proof["witnesses"]
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("Missing retirement witnesses"))?;
        let prefix = format!("results/cases/{case}/");
        let known: Vec<_> = self
            .paths
            .keys()
            .filter(|n| n.starts_with(&prefix))
            .cloned()
            .collect();
        if !known.contains(&format!("{prefix}case.json"))
            || known.iter().any(|name| !expected.contains_key(name))
        {
            return Err(invalid("Retirement receipt omits current case witnesses"));
        }
        for (name, sha) in expected {
            if self.hash(name)?
                != sha
                    .as_str()
                    .ok_or_else(|| invalid("Invalid witness hash"))?
            {
                return Err(invalid("Retired witness changed"));
            }
        }
        Ok(true)
    }
    fn cases(&mut self, service: &str) -> Result<Vec<String>> {
        if !SERVICES.contains(&service) {
            return Err(invalid("Unknown OpenObserve service"));
        }
        let directory = self.root.join("results/cases");
        if !regular(&directory, true)? {
            return Ok(Vec::new());
        }
        let mut directories: Vec<_> = directory
            .read_dir()?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?;
        directories.sort();
        let mut result = Vec::new();
        for path in directories {
            if !regular(&path, true)? {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| invalid("Invalid case name"))?;
            if !identifier(name, 32) {
                return Err(invalid("Invalid owned case identity"));
            }
            let metadata = path.join("case.json");
            if !regular(&metadata, false)? {
                if path.read_dir()?.next().is_some() {
                    return Err(invalid("Unidentified preserved case lacks case.json"));
                }
                continue;
            }
            let before = hash_file(&metadata)?;
            let value = data(&metadata)?;
            if hash_file(&metadata)? != before {
                return Err(invalid("Case metadata changed during custody check"));
            }
            self.hashes
                .insert(format!("results/cases/{name}/case.json"), json!(before));
            let selected = value.get("service").map_or(Ok("openobserve"), |v| {
                v.as_str().ok_or_else(|| invalid("Invalid case service"))
            })?;
            if !self.retired(name)? && selected == service {
                result.push(format!("results/cases/{name}"));
            }
        }
        Ok(result)
    }
    fn down_plan(&mut self, service: &str) -> Result<Value> {
        let mut cases = Vec::new();
        for case in self.cases(service)? {
            let directory = self.root.join(&case).join("openobserve");
            let started = (regular(&directory, true)?
                && directory.read_dir()?.next().transpose()?.is_some())
                || regular(&self.root.join(&case).join("publisher.log"), false)?;
            if !started {
                continue;
            }
            if !regular(&directory.join("fenced.json"), false)? {
                return Err(invalid(
                    "Unfenced publication requires explicit investigation",
                ));
            }
            // An existing fence cannot stand in for deleted signal journals.
            // Reuse the stopped-history checker rather than a second fence policy.
            live::fence(self.root, &directory)?;
            cases.push(case);
        }
        Ok(json!({"cases":cases,"witnesses":self.witnesses()?}))
    }
}
fn no_actors(request: &Value) -> Result<()> {
    if !field(request, "actors")?
        .as_array()
        .ok_or_else(|| invalid("Invalid actor list"))?
        .is_empty()
    {
        return Err(invalid("A live actor prevents lifecycle custody"));
    }
    Ok(())
}
fn service(request: &Value) -> Result<&str> {
    let value = text(request, "service")?;
    if !SERVICES.contains(&value) {
        return Err(invalid("Unknown backend service"));
    }
    Ok(value)
}
fn stopped(row: &Value) -> Result<Value> {
    let id = text(row, "Id")?;
    let state = field(row, "State")?;
    if !identifier(id, 64)
        || state["Running"] != false
        || state["Restarting"] != false
        || state["Paused"] != false
        || state["Dead"] != false
        || state["Pid"].as_u64() != Some(0)
        || state["Status"] != "exited"
    {
        return Err(invalid("Backend is not exactly stopped"));
    }
    let restart = field(row, "RestartCount")?
        .as_u64()
        .ok_or_else(|| invalid("Invalid restart count"))?;
    let started = text(state, "StartedAt")?;
    let finished = text(state, "FinishedAt")?;
    let start = DateTime::parse_from_rfc3339(started).map_err(std::io::Error::other)?;
    let end = DateTime::parse_from_rfc3339(finished).map_err(std::io::Error::other)?;
    if start.timestamp() <= 0 || end < start {
        return Err(invalid("Invalid stopped incarnation times"));
    }
    Ok(json!({"restart_count":restart,"started_at":started,"finished_at":finished,"pid":0}))
}
fn strings(value: &Value) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for v in value
        .as_array()
        .ok_or_else(|| invalid("Expected custody name array"))?
    {
        let name = v
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
            .ok_or_else(|| invalid("Invalid custody name"))?;
        if !names.insert(name.to_owned()) {
            return Err(invalid("Duplicate custody name"));
        }
    }
    Ok(names)
}
pub(super) fn check(root: &Path, request: &Value) -> Result<Value> {
    if root.canonicalize()? != root {
        return Err(invalid("Custody root must be physical"));
    }
    regular(&root.join("results"), true)?;
    let mode = text(request, "mode")?;
    if mode == "retired" {
        let path = Path::new(text(request, "case")?);
        let parts: Vec<_> = path.components().collect();
        if parts.len() != 3 || parts[0].as_os_str() != "results" || parts[1].as_os_str() != "cases"
        {
            return Err(invalid("Invalid retirement case"));
        }
        let case = parts[2]
            .as_os_str()
            .to_str()
            .ok_or_else(|| invalid("Invalid case name"))?;
        if !identifier(case, 32) {
            return Err(invalid("Invalid retirement identity"));
        }
        let values = registry(root)?;
        if values.get(case).is_none() {
            return Ok(json!(false));
        }
        return Ok(json!(Catalog::new(root)?.retired(case)?));
    }
    let mut catalog = Catalog::new(root)?;
    match mode {
        "witnesses" => catalog.witnesses(),
        "cases" => Ok(json!(catalog.cases(service(request)?)?)),
        "pre-stop" => {
            no_actors(request)?;
            Ok(json!(true))
        }
        "down-plan" => {
            no_actors(request)?;
            catalog.down_plan(service(request)?)
        }
        "down-stable" | "down-receipt" => {
            no_actors(request)?;
            let service = service(request)?;
            let plan = catalog.down_plan(service)?;
            if plan != request["plan"] {
                return Err(invalid("Source witnesses changed during readback"));
            }
            if mode == "down-stable" {
                return Ok(json!(true));
            }
            let row = field(request, "container")?;
            let incarnation = stopped(row)?;
            Ok(
                json!({"service":service,"container":text(row,"Id")?,"incarnation":incarnation,"witnesses":plan["witnesses"],"verified":true,"scope":"All acknowledged logical values reconciled; original failures remain documented"}),
            )
        }
        "destroy" => {
            no_actors(request)?;
            if !strings(field(request, "foreign_roles")?)?.is_empty() {
                return Err(invalid(
                    "Native platform state requires its own verified teardown before project destruction",
                ));
            }
            let project = text(request, "project")?;
            let names = strings(field(request, "volume_names")?)?;
            let labelled = strings(field(request, "project_volume_names")?)?;
            if !labelled.is_subset(&names) {
                return Err(invalid("Inconsistent positive volume inventories"));
            }
            let witnesses = catalog.witnesses()?;
            let mut authorized = BTreeSet::new();
            let mut active = Vec::new();
            let mut found = BTreeSet::new();
            let mut ids = BTreeSet::new();
            for backend in field(request, "backends")?
                .as_array()
                .ok_or_else(|| invalid("Invalid backend roster"))?
            {
                let service = service(backend)?;
                if !found.insert(service) {
                    return Err(invalid("Duplicate backend"));
                }
                let cases = catalog.cases(service)?;
                active.extend(cases.clone());
                let row = &backend["container"];
                if row.is_null() {
                    if !cases.is_empty() {
                        return Err(invalid(
                            "Preserved cases lack their owned backend container",
                        ));
                    }
                    if backend["volume_present"] != false
                        || names.contains(&format!("{project}_{service}"))
                    {
                        return Err(invalid("Unverified detached volume must be preserved"));
                    }
                    continue;
                }
                let id = text(row, "Id")?;
                if !ids.insert(id) {
                    return Err(invalid("Repeated backend identity"));
                }
                let incarnation = stopped(row)?;
                let receipt_path = root
                    .join("results/verified-down")
                    .join(format!("{service}.json"));
                if !regular(&receipt_path, false)? {
                    return Err(invalid(
                        "No verified teardown receipt; preserve failed data",
                    ));
                }
                let receipt = data(&receipt_path)?;
                if receipt["verified"] != true
                    || receipt["service"] != service
                    || receipt["container"] != id
                    || receipt["witnesses"] != witnesses
                    || receipt["incarnation"] != incarnation
                {
                    return Err(invalid(
                        "Stale teardown receipt, missing incarnation or changed witnesses",
                    ));
                }
                let mounted: BTreeSet<_> = field(row, "Mounts")?
                    .as_array()
                    .ok_or_else(|| invalid("Invalid backend mounts"))?
                    .iter()
                    .filter(|m| m["Type"] == "volume")
                    .map(|m| text(m, "Name").map(str::to_owned))
                    .collect::<Result<_>>()?;
                let mut inspected = BTreeSet::new();
                for volume in field(backend, "volumes")?
                    .as_array()
                    .ok_or_else(|| invalid("Invalid volume proofs"))?
                {
                    let name = text(volume, "Name")?;
                    if !mounted.contains(name)
                        || !inspected.insert(name.to_owned())
                        || volume["project"] != project
                    {
                        return Err(invalid("Foreign volume prevents destruction"));
                    }
                }
                if inspected != mounted {
                    return Err(invalid("Missing mounted-volume proof"));
                }
                authorized.extend(mounted);
            }
            if found.len() != SERVICES.len() {
                return Err(invalid("Incomplete backend roster"));
            }
            if !authorized.is_subset(&names) || labelled != authorized {
                return Err(invalid(
                    "Inspected project volumes changed before destruction",
                ));
            }
            if labelled
                .iter()
                .chain(
                    names
                        .iter()
                        .filter(|n| n.starts_with(&format!("{project}_"))),
                )
                .any(|n| !authorized.contains(n))
            {
                return Err(invalid("Unverified project volume prevents destruction"));
            }
            Ok(json!({"active_cases":active,"witnesses":witnesses}))
        }
        _ => Err(invalid("Unknown lifecycle custody operation")),
    }
}
