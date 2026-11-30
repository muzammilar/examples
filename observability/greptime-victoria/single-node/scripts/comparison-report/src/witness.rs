//! Admit local lifecycle and recovery evidence without contacting either backend.
use super::{
    BACKENDS, SIGNALS, digest, directories, field, files, invalid, name, open_evidence,
    optional_dir, read_bytes, relative, required, required_bytes, stamp, text, uint,
};
use serde_core::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, Visitor},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    path::{Component, Path, PathBuf},
};

type Witnesses = BTreeMap<String, String>;

const WITNESS_NAMES: [&str; 4] = [
    "case.json",
    "fixture.json",
    "requests.jsonl",
    "configuration.json",
];

struct ReceiptObject(Map<String, Value>);

impl<'de> Deserialize<'de> for ReceiptObject {
    fn deserialize<D: Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = ReceiptObject;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("a receipt object with unique keys")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut reader: A) -> Result<Self::Value, A::Error> {
                let mut result = Map::new();
                while let Some(key) = reader.next_key::<String>()? {
                    if result.contains_key(&key) {
                        return Err(A::Error::custom(format!("Duplicate receipt key: {key}")));
                    }
                    let value = if key == "witnesses" {
                        Value::Object(reader.next_value::<ReceiptObject>()?.0)
                    } else {
                        reader.next_value()?
                    };
                    result.insert(key, value);
                }
                Ok(ReceiptObject(result))
            }
        }
        source.deserialize_map(ObjectVisitor)
    }
}

fn receipt(raw: &[u8]) -> io::Result<Value> {
    let object: ReceiptObject = serde_json::from_slice(raw).map_err(io::Error::other)?;
    Ok(Value::Object(object.0))
}

fn saved_receipt(path: &Path) -> io::Result<Value> {
    receipt(&required_bytes(path)?)
}

fn identifier(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn evidence_path(root: &Path, value: &str) -> io::Result<PathBuf> {
    let path = Path::new(value);
    if !path.starts_with("results")
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || !value.split('/').all(|part| !part.is_empty() && part != ".")
    {
        return Err(invalid(format!(
            "Evidence is outside the owned results: {value}"
        )));
    }
    let full = root.join(path);
    for parent in full
        .ancestors()
        .skip(1)
        .take_while(|parent| *parent != root)
    {
        if !optional_dir(parent)? {
            return Err(invalid(format!(
                "Missing evidence parent: {}",
                parent.display()
            )));
        }
    }
    Ok(full)
}

fn walk(root: &Path, directory: &Path, witnesses: &mut Witnesses) -> io::Result<()> {
    for path in files(directory)? {
        let mode = path.symlink_metadata()?.file_type();
        if mode.is_symlink() {
            return Err(invalid(format!("Linked witness: {}", path.display())));
        }
        if mode.is_dir() {
            walk(root, &path, witnesses)?;
        } else if WITNESS_NAMES.contains(&name(&path)?) {
            let mut file = open_evidence(&path)?.ok_or_else(|| invalid("Evidence disappeared"))?;
            let mut hash = Sha256::new();
            io::copy(&mut file, &mut hash)?;
            witnesses.insert(
                relative(&path, root)?.into(),
                format!("{:x}", hash.finalize()),
            );
        }
    }
    Ok(())
}

fn receipt_cases(value: &Value) -> io::Result<BTreeSet<String>> {
    let ids = field(value, "cases")?
        .as_array()
        .ok_or_else(|| invalid("Invalid receipt case list"))?;
    let mut bound = BTreeSet::new();
    for id in ids {
        let id = id
            .as_str()
            .filter(|id| identifier(id))
            .ok_or_else(|| invalid("Invalid receipt case ID"))?;
        if !bound.insert(id.into()) {
            return Err(invalid("Duplicate receipt case ID"));
        }
    }
    Ok(bound)
}

struct Inventory {
    witnesses: Witnesses,
    cases: BTreeSet<String>,
    retired: BTreeMap<String, String>,
}

impl Inventory {
    fn read(root: &Path) -> io::Result<Self> {
        let results = root.join("results");
        if !optional_dir(&results)? {
            return Err(invalid("Missing local results directory"));
        }
        let mut witnesses = Witnesses::new();
        let mut cases = BTreeSet::new();
        let entries = results.join("cases");
        for directory in directories(&entries)? {
            let case = directory.join("case.json");
            let run = name(&directory)?;
            if !identifier(run)
                || text(&required(&case)?, "run")? != run
                || text(&required(&directory.join("fixture.json"))?, "run")? != run
            {
                return Err(invalid(format!(
                    "Case identity differs: {}",
                    directory.display()
                )));
            }
            cases.insert(run.into());
        }
        walk(root, &entries, &mut witnesses)?;
        let registry = results.join("retired-cases.json");
        let retired: BTreeMap<String, String> = match read_bytes(&registry)? {
            Some(raw) => serde_json::from_value(receipt(&raw)?).map_err(io::Error::other)?,
            None => BTreeMap::new(),
        };
        let inventory = Self {
            witnesses,
            cases,
            retired,
        };
        inventory.verify_retirements(root)?;
        Ok(inventory)
    }

    fn verify_retirements(&self, root: &Path) -> io::Result<()> {
        let mut archives = BTreeMap::<_, BTreeSet<_>>::new();
        for (run, archive) in &self.retired {
            if !self.cases.contains(run) {
                return Err(invalid("Retired fixture lacks owned case evidence"));
            }
            archives.entry(archive).or_default().insert(run.clone());
        }
        for (archive, runs) in archives {
            let path = evidence_path(root, archive)?;
            let components: Vec<_> = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .iter()
                .collect();
            if components.len() != 4
                || components[1] != "teardowns"
                || !components[2].to_str().is_some_and(identifier)
                || components[3] != "status.json"
            {
                return Err(invalid("Retired fixture lacks completed cleanup evidence"));
            }
            let final_state = saved_receipt(&path)?;
            let stopped = saved_receipt(&path.with_file_name("verified-down.json"))?;
            let plan = saved_receipt(&path.with_file_name("plan.json"))?;
            let mut projected = final_state.clone();
            let status = projected
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid final receipt"))?;
            status.remove("owned_resources_absent");
            let image = status.remove("removed_workload_image_id");
            if final_state["owned_resources_absent"] != true
                || !image.as_ref().and_then(Value::as_str).is_some_and(image_id)
                || stopped["verified"] != true
                || plan["state"] != "removed"
                || projected != stopped
                || receipt_cases(&stopped)? != runs
            {
                return Err(invalid("Retired fixture lacks completed cleanup evidence"));
            }
            let sealed: Witnesses = serde_json::from_value(field(&stopped, "witnesses")?.clone())
                .map_err(io::Error::other)?;
            for (name, hash) in &sealed {
                if self.witnesses.get(name) != Some(hash) {
                    return Err(invalid(format!("Retired witness changed: {name}")));
                }
            }
            for run in runs {
                let prefix = format!("results/cases/{run}/");
                if self
                    .witnesses
                    .range(prefix.clone()..)
                    .take_while(|(path, _)| path.starts_with(&prefix))
                    .any(|(path, _)| !sealed.contains_key(path))
                {
                    return Err(invalid(format!("Retired witness roster changed: {run}")));
                }
            }
        }
        Ok(())
    }

    fn active(&self) -> BTreeSet<String> {
        self.cases
            .iter()
            .filter(|run| !self.retired.contains_key(*run))
            .cloned()
            .collect()
    }
}

fn image_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub fn inventory(root: &Path) -> io::Result<Value> {
    let observed = Inventory::read(root)?;
    Ok(json!({"witnesses":observed.witnesses,"retired":observed.retired,"cases":observed.active()}))
}

pub fn teardown(root: &Path) -> io::Result<Value> {
    let observed = Inventory::read(root)?;
    let receipt = saved_receipt(&root.join("results/verified-down.json"))?;
    let plan = saved_receipt(&root.join("results/plan.json"))?;
    let sealed: Witnesses =
        serde_json::from_value(field(&receipt, "witnesses")?.clone()).map_err(io::Error::other)?;
    if receipt["verified"] != true
        || plan["state"] != "removed"
        || sealed != observed.witnesses
        || receipt_cases(&receipt)? != observed.active()
    {
        return Err(invalid("Missing or stale verified teardown receipt"));
    }
    Ok(receipt)
}

fn actor<'a>(root: &Path, value: &'a str) -> io::Result<(PathBuf, &'a str, &'a str, &'a str)> {
    let path = evidence_path(root, value)?;
    optional_dir(&path)?;
    let mut parts = value.split('/');
    let (Some("results"), Some("cases"), Some(run), Some(backend), Some(signal), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(invalid("Invalid actor evidence path"));
    };
    if !identifier(run) || !BACKENDS.contains(&backend) || !SIGNALS.contains(&signal) {
        return Err(invalid("Invalid actor identity"));
    }
    Ok((path, run, backend, signal))
}

fn journal(path: &Path, mut visit: impl FnMut(Value) -> io::Result<()>) -> io::Result<()> {
    let Some(raw) = read_bytes(path)? else {
        return Ok(());
    };
    // The live writer can be between writes. Only a complete JSONL row is an observation.
    if let Some(end) = raw.iter().rposition(|&byte| byte == b'\n') {
        for row in raw[..end]
            .split(|&byte| byte == b'\n')
            .filter(|row| !row.is_empty())
        {
            let value = serde_json::from_slice(row).map_err(io::Error::other)?;
            visit(value)?;
        }
    }
    Ok(())
}

pub fn live(root: &Path, since: &str, directories: &[String]) -> io::Result<Value> {
    let cutoff = if since == "-" {
        None
    } else {
        Some(stamp(since)?)
    };
    let mut result = Vec::with_capacity(directories.len());
    for directory in directories {
        let (path, run, _, signal) = actor(root, directory)?;
        let mut accepted = 0;
        let mut unacknowledged = 0;
        if cutoff.is_none() {
            journal(&path.join("requests.jsonl"), |row| {
                if text(&row, "signal")? != signal {
                    return Err(invalid("Foreign request signal"));
                }
                if text(&row, "event")? == "response" {
                    if text(&row, "outcome")? == "accepted" {
                        accepted += 1;
                    } else {
                        unacknowledged += 1;
                    }
                }
                Ok(())
            })?;
        }
        let (mut old, mut recent, mut fresh) = (false, false, false);
        journal(&path.join("reads.jsonl"), |row| {
            if text(&row, "signal")? != signal || text(&row, "event")? != "read" {
                return Err(invalid("Foreign actor read"));
            }
            if text(&row, "result")? == "visible" {
                match text(&row, "kind")? {
                    "old" => old = true,
                    "recent" if text(&row, "run")? == run => {
                        recent = true;
                        if let Some(cutoff) = cutoff {
                            fresh |= stamp(text(&row, "ack_completed_at")?)? > cutoff;
                        }
                    }
                    "recent" => return Err(invalid("Foreign recent read")),
                    _ => return Err(invalid("Unknown read kind")),
                }
            }
            Ok(())
        })?;
        result.push(json!({"ready": accepted >= 5 && old && recent,
            "accepted_requests":accepted, "unacknowledged_requests":unacknowledged,
            "post_restart_visible":fresh}));
    }
    Ok(result.into())
}

struct Delivery {
    written: u64,
    acknowledged: u64,
    accepted: Vec<(u64, u64)>,
}

fn terminal_history(history: &[u8], signal: &str, limit: u64) -> io::Result<Delivery> {
    let mut result = Delivery {
        written: 0,
        acknowledged: 0,
        accepted: Vec::new(),
    };
    let mut intent = None;
    for row in serde_json::Deserializer::from_slice(history).into_iter::<Value>() {
        let row = row.map_err(io::Error::other)?;
        let first = uint(&row, "first")?;
        let end = uint(&row, "last_exclusive")?;
        let checksum = text(&row, "body_sha256")?;
        if text(&row, "signal")? != signal || end <= first || end > limit {
            return Err(invalid("Request range or signal differs from fixture"));
        }
        match text(&row, "event")? {
            "intent" if intent.is_none() && first == result.written => {
                intent = Some((first, end, checksum.to_owned()));
                result.written = end;
            }
            "response"
                if intent
                    .take()
                    .is_some_and(|(a, b, c)| (a, b, c.as_str()) == (first, end, checksum)) =>
            {
                match text(&row, "outcome")? {
                    "accepted" => {
                        result.acknowledged += end - first;
                        result.accepted.push((first, end));
                    }
                    "unacknowledged" | "partial-acceptance" | "ambiguous-or-rejected" => (),
                    _ => return Err(invalid("Unknown request outcome")),
                }
            }
            _ => return Err(invalid("Request response differs from its intent")),
        }
    }
    Ok(result)
}

pub fn readback(root: &Path, directory: &str, report: &str) -> io::Result<Value> {
    let (path, run, backend, signal) = actor(root, directory)?;
    let fixture_path = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("Missing case"))?;
    let fixture = required(&fixture_path.join("fixture.json"))?;
    let history = required_bytes(&path.join("requests.jsonl"))?;
    let report = required(&evidence_path(root, report)?)?;
    let result = field(&report, "result")?;
    let unexpected = field(result, "unexpected_ids")?;
    if text(&fixture, "run")? != run
        || report["fixture"] != fixture
        || report["backend"] != backend
        || report["signal"] != signal
        || report["mode"] != "verify-history"
        || report["protocol"] != "otlp"
        || report["complete"] != true
        || report["history_sha256"] != digest(&history)
        || !(unexpected.is_null() || unexpected.as_array().is_some_and(Vec::is_empty))
    {
        return Err(invalid(
            "Incomplete, unexpected or foreign warehouse readback",
        ));
    }

    let limit = if signal == "logs" {
        uint(&fixture, "logs")?
    } else {
        uint(&fixture, "series")?
            .checked_mul(uint(&fixture, "points")?)
            .ok_or_else(|| invalid("Fixture size overflow"))?
    };
    let delivery = terminal_history(&history, signal, limit)?;
    let missing = field(result, "missing_acknowledged_ids")?;
    let mut last = None;
    let mut count = 0;
    if !missing.is_null() {
        for id in missing
            .as_array()
            .ok_or_else(|| invalid("Invalid absent ACK list"))?
        {
            let id = id
                .as_u64()
                .ok_or_else(|| invalid("Invalid absent ACK ID"))?;
            let position = delivery.accepted.partition_point(|&(_, end)| end <= id);
            if !delivery
                .accepted
                .get(position)
                .is_some_and(|&(start, _)| start <= id)
                || last.is_some_and(|last| id <= last)
            {
                return Err(invalid("Invalid or duplicate absent ACK ID"));
            }
            last = Some(id);
            count += 1;
        }
    }
    let acknowledged = uint(result, "acknowledged_records")?;
    let present = uint(result, "acknowledged_present")?;
    if Some(acknowledged) != present.checked_add(count)
        || acknowledged != delivery.acknowledged
        || uint(result, "ambiguous_records")? != delivery.written - delivery.acknowledged
        || Some(uint(result, "ambiguous_records")?)
            != uint(result, "ambiguous_present")?
                .checked_add(uint(result, "ambiguous_absent_at_cut")?)
    {
        return Err(invalid("Readback ACK counts disagree with the fixture"));
    }
    Ok(report)
}
