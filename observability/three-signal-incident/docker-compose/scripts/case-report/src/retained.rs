//! Typed retained-readback qualification; process control and publication stay in Python.
use crate::{BACKENDS, INPUT_LIMIT, SIGNALS, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};
type Result<T> = io::Result<T>;
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Backend {
    Greptime,
    Victoria,
    Grafana,
}
impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Greptime => "greptime",
            Self::Victoria => "victoria",
            Self::Grafana => "grafana",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Signal {
    Metrics,
    Logs,
    Traces,
}
impl Signal {
    fn name(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Logs => "logs",
            Self::Traces => "traces",
        }
    }
}
#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Fixture {
    run: String,
    payload_seed: String,
    start_ms: i64,
    requests: u64,
    logs_per_request: u64,
    metric_points: u64,
}
#[derive(Deserialize)]
struct Counts {
    missing_acknowledged_ids: Option<Vec<u64>>,
    unexpected_ids: Option<Vec<u64>>,
    duplicate_copies_returned_by_query: u64,
}
#[derive(Deserialize)]
struct SignalReport {
    complete: bool,
    counts: Counts,
    history_sha256: String,
    exact_attribute_type_fidelity: Option<bool>,
}
#[derive(Deserialize)]
struct Readback {
    backend: Backend,
    fixture: Fixture,
    projection_diagnostic: Option<bool>,
    signals: BTreeMap<Signal, SignalReport>,
}
#[derive(Deserialize)]
struct ReadEvent {
    signal: Signal,
    kind: String,
    result: String,
    ack_completed_at: Option<String>,
}

fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
fn unlinked(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if fs::symlink_metadata(p)?.is_symlink() {
            return Err(invalid("Linked retained evidence path"));
        }
    }
    Ok(())
}
struct Owner {
    root: PathBuf,
}
impl Owner {
    fn path(&self, path: &Path) -> Result<PathBuf> {
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        if full.components().any(|c| matches!(c, Component::ParentDir))
            || !full.starts_with(self.root.join("results"))
        {
            return Err(invalid("Retained evidence escaped this example"));
        }
        Ok(full)
    }
    fn present(&self, path: &Path) -> Result<bool> {
        let path = self.path(path)?;
        for p in path.ancestors().skip(1) {
            match fs::symlink_metadata(p) {
                Ok(m) if m.is_symlink() => {
                    return Err(invalid("Linked optional retained evidence ancestry"));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn file<T>(
        &self,
        path: &Path,
        live: bool,
        read: impl FnOnce(&mut File) -> Result<T>,
    ) -> Result<T> {
        let path = self.path(path)?;
        unlinked(&path)?;
        let before = fs::symlink_metadata(&path)?;
        if !before.is_file() {
            return Err(invalid("Expected regular retained evidence"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let opened = file.metadata()?;
        if (!live && stamp(&before) != stamp(&opened))
            || (live
                && (before.dev() != opened.dev()
                    || before.ino() != opened.ino()
                    || opened.len() < before.len()))
        {
            return Err(invalid("Retained evidence changed before reading"));
        }
        let result = read(&mut file)?;
        unlinked(&path)?;
        let after = file.metadata()?;
        let named = fs::symlink_metadata(path)?;
        if live {
            if !named.is_file()
                || before.dev() != named.dev()
                || before.ino() != named.ino()
                || after.len() < before.len()
            {
                return Err(invalid("Live history was replaced/truncated"));
            }
        } else if stamp(&before) != stamp(&after) || stamp(&before) != stamp(&named) {
            return Err(invalid("Retained evidence changed during reading"));
        }
        Ok(result)
    }
    fn bytes(&self, path: &Path, live: bool) -> Result<Vec<u8>> {
        self.file(path, live, |file| {
            let mut raw = Vec::new();
            file.take((INPUT_LIMIT + 1) as u64).read_to_end(&mut raw)?;
            if raw.len() > INPUT_LIMIT {
                return Err(invalid("Oversized retained evidence"));
            }
            Ok(raw)
        })
    }
    fn document(&self, path: &Path) -> Result<Value> {
        serde_json::from_slice(&self.bytes(path, false)?).map_err(io::Error::other)
    }
    fn hash(&self, path: &Path) -> Result<String> {
        self.file(path, false, |file| {
            let mut hash = Sha256::new();
            let mut buffer = [0u8; 65536];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                hash.update(&buffer[..n]);
            }
            Ok(format!("{:x}", hash.finalize()))
        })
    }
    fn children(&self, path: &Path) -> Result<Vec<PathBuf>> {
        let path = self.path(path)?;
        if !self.present(&path)? {
            return Ok(vec![]);
        }
        unlinked(&path)?;
        let mut out = vec![];
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_type()?.is_symlink() {
                return Err(invalid("Linked retained evidence child"));
            }
            out.push(entry.path());
        }
        out.sort();
        Ok(out)
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    v.get(key)
        .ok_or_else(|| invalid(format!("Missing retained field {key}")))
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    field(v, key)?
        .as_str()
        .ok_or_else(|| invalid(format!("Expected string {key}")))
}
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(io::Error::other)
}
fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn source_hashes(owner: &Owner, directory: &Path) -> Result<Value> {
    let mut hashes = BTreeMap::new();
    for signal in SIGNALS {
        hashes.insert(
            signal,
            owner.hash(&directory.join(signal).join("requests.jsonl"))?,
        );
    }
    Ok(json!(hashes))
}
fn fence(owner: &Owner, directory: &Path) -> Result<Value> {
    let hashes = source_hashes(owner, directory)?;
    let path = directory.join("fenced.json");
    if owner.present(&path)? {
        let receipt = owner.document(&path)?;
        if receipt.get("actors_stopped") != Some(&Value::Bool(true))
            || receipt.get("histories") != Some(&hashes)
        {
            return Err(invalid(
                "Previously fenced source changed or actors not stopped",
            ));
        }
        return Ok(receipt);
    }
    Ok(json!({"actors_stopped":true,"histories":hashes}))
}
// Contextual qualification is confined to one declared case/backend generation.
fn contextual_fixture(
    owner: &Owner,
    backend: &str,
    fixture: &Path,
    directory: &Path,
) -> Result<Fixture> {
    let directory = owner.path(directory)?;
    let case = directory
        .parent()
        .ok_or_else(|| invalid("Missing readback case"))?;
    if case.parent() != Some(owner.root.join("results/cases").as_path())
        || directory.file_name().and_then(|v| v.to_str()) != Some(backend)
        || owner.path(fixture)? != case.join("fixture.json")
    {
        return Err(invalid("Readback escaped its case/backend layout"));
    }
    let fixture: Fixture = decode(owner.document(fixture)?)?;
    let id = case
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| invalid("Invalid source case"))?;
    let metadata = owner.document(&case.join("case.json"))?;
    if fixture.run != id
        || metadata
            .get("run")
            .is_some_and(|run| run.as_str() != Some(id))
    {
        return Err(invalid("Fixture run differs from its owning case"));
    }
    Ok(fixture)
}
fn readback(
    owner: &Owner,
    path: &Path,
    context: Option<(&str, &Path, &Path, bool)>,
) -> Result<(Value, Readback, bool, String)> {
    let raw = owner.bytes(path, false)?;
    let value: Value = serde_json::from_slice(&raw).map_err(io::Error::other)?;
    let parsed: Readback = decode(value.clone())?;
    if parsed.signals.len() != 3 {
        return Err(invalid("Incomplete three-signal readback inventory"));
    }
    let mut missing = false;
    for (signal, record) in &parsed.signals {
        let unexpected = record.counts.unexpected_ids.as_ref();
        let absent = record.counts.missing_acknowledged_ids.as_ref();
        if !record.complete || unexpected.is_none_or(|ids| !ids.is_empty()) || absent.is_none() {
            return Err(invalid(format!(
                "Incomplete or unexpected {} readback",
                signal.name()
            )));
        }
        if !digest_valid(&record.history_sha256) {
            return Err(invalid("Malformed readback source digest"));
        }
        missing |= !absent.unwrap().is_empty();
    }
    if let Some((backend, fixture, directory, projection)) = context {
        if parsed.backend.name() != backend
            || parsed.fixture != contextual_fixture(owner, backend, fixture, directory)?
            || parsed.projection_diagnostic != Some(projection)
        {
            return Err(invalid("Readback backend/fixture/projection differs"));
        }
        if !owner.present(&directory.join("fenced.json"))? {
            return Err(invalid("Unfenced source cannot qualify readback"));
        }
        let receipt = fence(owner, directory)?;
        for (signal, record) in &parsed.signals {
            if receipt["histories"][signal.name()] != record.history_sha256 {
                return Err(invalid("Readback differs from frozen source"));
            }
            if record.exact_attribute_type_fidelity.is_none()
                || (!projection && record.exact_attribute_type_fidelity == Some(false))
            {
                return Err(invalid("Strict type fidelity remains unqualified"));
            }
        }
    }
    Ok((value, parsed, missing, format!("{:x}", Sha256::digest(raw))))
}
fn case_witnesses(owner: &Owner, case: &Path) -> Result<Value> {
    let mut files = vec![case.join("fixture.json"), case.join("grafana/fenced.json")];
    for directory in owner.children(&case.join("grafana"))? {
        if directory.is_dir() && owner.present(&directory.join("requests.jsonl"))? {
            files.push(directory.join("requests.jsonl"));
        }
    }
    if owner.present(&case.join("status.json"))? {
        files.push(case.join("status.json"));
    }
    let mut hashes = BTreeMap::new();
    for path in files {
        hashes.insert(
            path.strip_prefix(&owner.root)
                .map_err(io::Error::other)?
                .to_str()
                .ok_or_else(|| invalid("Non-UTF8 witness"))?
                .to_owned(),
            owner.hash(&path)?,
        );
    }
    Ok(json!(hashes))
}
fn retired(owner: &Owner, case: &Path) -> Result<bool> {
    let registry = owner.root.join("results/retired-cases.json");
    if !owner.present(&registry)? {
        return Ok(false);
    }
    let entries = owner.document(&registry)?;
    let id = case
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("Invalid retired case"))?;
    let Some(reference) = entries.get(id) else {
        return Ok(false);
    };
    let relative = reference
        .as_str()
        .ok_or_else(|| invalid("Invalid retired receipt path"))?;
    let receipt = owner.document(&owner.root.join(relative))?;
    if receipt.get("owned_resources_absent") != Some(&Value::Bool(true))
        || !field(&receipt, "cases")?
            .as_array()
            .ok_or_else(|| invalid("Invalid retired cases"))?
            .iter()
            .any(|v| v == id)
    {
        return Err(invalid("Retired fixture lacks completed cleanup evidence"));
    }
    let hashes = field(&receipt, "witnesses")?
        .as_object()
        .ok_or_else(|| invalid("Invalid retired witness inventory"))?;
    for (name, expected) in hashes {
        if owner.hash(&owner.root.join(name))? != expected.as_str().unwrap_or("") {
            return Err(invalid(format!("Retired witness changed: {name}")));
        }
    }
    // A truncated archive roster cannot retire extant source evidence.
    let mut pending = vec![
        case.parent()
            .ok_or_else(|| invalid("Invalid retired case"))?
            .to_path_buf(),
    ];
    let mut required = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        for path in owner.children(&directory)? {
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|name| {
                    matches!(
                        name,
                        "case.json"
                            | "fixture.json"
                            | "requests.jsonl"
                            | "configuration.json"
                            | "fenced.json"
                    )
                })
            {
                let name = path
                    .strip_prefix(&owner.root)
                    .map_err(io::Error::other)?
                    .to_str()
                    .ok_or_else(|| invalid("Invalid retired witness path"))?
                    .to_owned();
                required.insert(name);
            }
        }
    }
    for name in [
        case.to_path_buf(),
        case.parent().unwrap().join("fixture.json"),
    ] {
        owner.hash(&name)?;
        required.insert(
            name.strip_prefix(&owner.root)
                .map_err(io::Error::other)?
                .to_str()
                .ok_or_else(|| invalid("Invalid fixture witness path"))?
                .to_owned(),
        );
    }
    for name in required {
        if !hashes.contains_key(&name) {
            return Err(invalid(
                "Retired cleanup evidence lacks its fixture witnesses",
            ));
        }
    }
    Ok(true)
}
fn audit_plan(owner: &Owner, selected: Option<Backend>) -> Result<Value> {
    let mut plan = vec![];
    for case in owner.children(&owner.root.join("results/cases"))? {
        if !case.is_dir() {
            continue;
        }
        if !owner.present(&case.join("case.json"))? {
            if !owner.children(&case)?.is_empty() {
                return Err(invalid(
                    "Retained case directory lacks case.json; reconcile before cleanup",
                ));
            }
            continue;
        }
        if retired(owner, &case.join("case.json"))? {
            continue;
        }
        let metadata = owner.document(&case.join("case.json"))?;
        for backend in BACKENDS {
            if selected.is_some_and(|v| v.name() != backend) {
                continue;
            }
            let directory = case.join(backend);
            if !owner.present(&directory.join("fenced.json"))? {
                for child in owner.children(&directory)? {
                    if child.is_dir() && owner.present(&child.join("requests.jsonl"))? {
                        return Err(invalid(
                            "Unfenced publication must be reconciled before continuing",
                        ));
                    }
                }
                continue;
            }
            fence(owner, &directory)?;
            contextual_fixture(owner, backend, &case.join("fixture.json"), &directory)?;
            if backend == "victoria" && metadata.get("kind") == Some(&json!("driver-control")) {
                let mut known = false;
                for diagnostic in owner.children(&case.join("projection-diagnostics"))? {
                    let status = diagnostic.join("status.json");
                    if owner.present(&status)?
                        && owner.document(&status)?.get("all_ack_values_present")
                            == Some(&Value::Bool(true))
                    {
                        known = true;
                    }
                }
                if !known {
                    return Err(invalid(
                        "Original typed failure needs its explicit diagnostic first",
                    ));
                }
            }
            plan.push(json!({"backend":backend,"fixture":case.join("fixture.json"),"directory":directory,"case":case.file_name().unwrap().to_str().ok_or_else(||invalid("Invalid case name"))?}));
        }
    }
    Ok(json!(plan))
}
fn live_ready(owner: &Owner, path: &Path, after: Option<&str>) -> Result<bool> {
    if !owner.present(path)? {
        return Ok(false);
    }
    let raw = owner.bytes(path, true)?;
    let complete = raw
        .iter()
        .rposition(|c| *c == b'\n')
        .map_or(&[][..], |i| &raw[..=i]);
    let after = after
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()
        .map_err(io::Error::other)?
        .map(|v| v.timestamp_micros());
    let mut found = BTreeSet::new();
    for line in complete.split(|c| *c == b'\n').filter(|l| !l.is_empty()) {
        let event: ReadEvent = serde_json::from_slice(line).map_err(io::Error::other)?;
        if !matches!(event.result.as_str(), "visible" | "fidelity-mismatch")
            || !matches!(event.kind.as_str(), "old" | "recent")
        {
            continue;
        }
        if let Some(after) = after
            && event.kind == "recent"
        {
            let stamp = chrono::DateTime::parse_from_rfc3339(
                event
                    .ack_completed_at
                    .as_deref()
                    .ok_or_else(|| invalid("Missing recent ACK time"))?,
            )
            .map_err(io::Error::other)?;
            if stamp.timestamp_micros() <= after {
                continue;
            }
        }
        found.insert((event.signal, event.kind));
    }
    Ok(found.len() == 6)
}
fn loki_summary(owner: &Owner, request: &Value) -> Result<Value> {
    let path = Path::new(text(request, "report")?);
    let case_id = text(request, "case")?;
    if case_id.is_empty() || case_id.contains('/') || case_id == "." || case_id == ".." {
        return Err(invalid("Invalid Loki source case"));
    }
    let case = owner.root.join("results/cases").join(case_id);
    let fixture = case.join("fixture.json");
    let directory = case.join("grafana");
    let (value, parsed, missing, sha) =
        readback(owner, path, Some(("grafana", &fixture, &directory, false)))?;
    if parsed.fixture.run != case_id {
        return Err(invalid("Loki report names another source case"));
    }
    if !matches!(
        text(request, "variant")?,
        "native" | "loki-read-window-168h"
    ) {
        return Err(invalid("Unknown Loki query variant"));
    }

    let no_duplicates = parsed
        .signals
        .values()
        .all(|v| v.counts.duplicate_copies_returned_by_query == 0);
    let before = field(request, "before")?;
    let after = field(request, "after")?;
    let mut signals = field(&value, "signals")?.clone();
    for signal in signals
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid signal map"))?
        .values_mut()
    {
        let counts = signal
            .get_mut("counts")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("Invalid counts"))?;
        for key in ["missing_acknowledged_ids", "unexpected_ids"] {
            let ids = counts
                .remove(key)
                .and_then(|v| v.as_array().cloned())
                .ok_or_else(|| invalid("Invalid ID list"))?;
            counts.insert(format!("{key}_count"), json!(ids.len()));
            counts.insert(format!("{key}_first_16"), json!(&ids[..ids.len().min(16)]));
            counts.insert(
                format!("{key}_last_16"),
                json!(&ids[ids.len().saturating_sub(16)..]),
            );
        }
    }
    if *after != case_witnesses(owner, &case)? {
        return Err(invalid("Loki final source witnesses differ"));
    }
    let unchanged = before == after;
    Ok(
        json!({"summary":{"case":text(request,"case")?,"variant":text(request,"variant")?,"raw_readback":owner.path(path)?.strip_prefix(&owner.root).map_err(io::Error::other)?.to_str().ok_or_else(||invalid("Invalid report path"))?,"raw_sha256":sha,"source_unchanged":unchanged,"all_ack_values_present":!missing,"no_returned_duplicates":no_duplicates,"signals":signals,"scope":"One read-only retained-history cut; no source replay/reset. Original failed verdict remains unchanged; missing query results alone do not distinguish physical loss from query/index visibility."},"passed":unchanged&&!missing&&no_duplicates}),
    )
}
pub(super) fn frozen_file<T>(
    root: &Path,
    path: &Path,
    read: impl FnOnce(&mut File) -> Result<T>,
) -> Result<T> {
    Owner { root: root.into() }.file(path, false, read)
}

pub fn run(root: &Path, mode: &str, request: Value) -> Result<Value> {
    let owner = Owner {
        root: if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        },
    };
    match mode {
        "classify" => {
            let path = Path::new(text(&request, "report")?);
            let context = if request.get("backend").is_some() {
                Some((
                    text(&request, "backend")?,
                    Path::new(text(&request, "fixture")?),
                    Path::new(text(&request, "directory")?),
                    field(&request, "projection")?
                        .as_bool()
                        .ok_or_else(|| invalid("Expected projection flag"))?,
                ))
            } else {
                None
            };
            let (value, parsed, missing, sha) = readback(&owner, path, context)?;
            let duplicates = parsed
                .signals
                .values()
                .any(|v| v.counts.duplicate_copies_returned_by_query != 0);
            Ok(json!({"value":value,"missing":missing,"duplicates":duplicates,"sha256":sha}))
        }
        "fence" => fence(&owner, Path::new(text(&request, "directory")?)),
        "case-witnesses" => case_witnesses(&owner, Path::new(text(&request, "case")?)),
        "retired" => Ok(json!(retired(&owner, Path::new(text(&request, "case")?))?)),
        "audit-plan" => audit_plan(
            &owner,
            request
                .get("selected")
                .filter(|v| !v.is_null())
                .cloned()
                .map(decode)
                .transpose()?,
        ),
        "ready" => Ok(json!(live_ready(
            &owner,
            Path::new(text(&request, "path")?),
            request
                .get("after")
                .filter(|v| !v.is_null())
                .map(|value| value
                    .as_str()
                    .ok_or_else(|| invalid("Expected readiness time string")))
                .transpose()?
        )?)),
        "loki-summary" => loki_summary(&owner, &request),
        _ => Err(invalid("Unknown retained evidence mode")),
    }
}
