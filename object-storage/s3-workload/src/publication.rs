//! Durable evidence for seed and case mutations, including incomplete phases.
use crate::{Result, require};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(crate) struct Journal {
    file: Arc<Mutex<fs::File>>,
    phase: String,
    run_id: String,
}
impl Journal {
    pub(crate) fn create(root: &Path, phase: &str) -> Result<Self> {
        require(
            root.is_dir(),
            "publication evidence root must already exist",
        )?;
        let directory = root.join("publication-history");
        require(
            !fs::symlink_metadata(&directory).is_ok_and(|m| m.file_type().is_symlink()),
            "refusing symlinked publication history",
        )?;
        fs::create_dir_all(&directory)?;
        let run_id = crate::evidence::unique_name();
        let path = directory.join(format!("{phase}-{run_id}.jsonl"));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.sync_all()?;
        fs::File::open(&directory)?.sync_all()?;
        fs::File::open(root)?.sync_all()?;
        let journal = Self {
            file: Arc::new(Mutex::new(file)),
            phase: phase.into(),
            run_id,
        };
        journal.append(
            json!({"stage":"begin","id":journal.run_id,"phase":phase,"run_id":journal.run_id}),
        )?;
        Ok(journal)
    }
    fn append(&self, mut value: Value) -> Result<()> {
        value["time_unix_seconds"] = json!(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs_f64()
        );
        let mut file = self
            .file
            .lock()
            .map_err(|_| "publication journal lock poisoned")?;
        serde_json::to_writer(&mut *file, &value)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    }
    pub(crate) fn attempt(&self, operation: &str, context: Value) -> Result<String> {
        let id = crate::evidence::unique_name();
        self.append(json!({"stage":"attempt", "id":id, "phase":self.phase, "run_id":self.run_id, "operation":operation, "context":context}))?;
        Ok(id)
    }
    /// This synchronous write follows the SDK result before another await.
    /// Cancellation before a result leaves the durable attempt unresolved.
    pub(crate) fn outcome<T, E: std::fmt::Display>(
        &self,
        id: &str,
        result: &std::result::Result<T, E>,
        acknowledged: Value,
    ) -> Result<()> {
        match result {
            Ok(_) => self.append(json!({"stage":"ack", "id":id, "response":acknowledged})),
            Err(error) => {
                self.append(json!({"stage":"ambiguous", "id":id, "error":error.to_string()}))
            }
        }
    }
    pub(crate) async fn observe<T, E, F>(
        &self,
        operation: &str,
        context: Value,
        future: F,
        acknowledged: impl FnOnce(&T) -> Value,
    ) -> Result<T>
    where
        F: std::future::Future<Output = std::result::Result<T, E>>,
        E: std::fmt::Display + Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let id = self.attempt(operation, context)?;
        let result = future.await;
        let response = result.as_ref().map(acknowledged).unwrap_or(Value::Null);
        self.outcome(&id, &result, response)?;
        result.map_err(Into::into)
    }
    pub(crate) fn bind_manifest(&self, records: &mut [crate::Record]) -> Result<()> {
        records
            .first_mut()
            .ok_or("publication phase cannot seal an empty manifest")?
            .extra
            .insert("publication_run_id".into(), json!(self.run_id));
        Ok(())
    }
    pub(crate) fn complete(&self, root: &Path, manifest: &str) -> Result<()> {
        let digest = crate::sha256(&root.join(format!("{manifest}.json")))?;
        self.append(json!({"stage":"complete","id":self.run_id,"phase":self.phase,"run_id":self.run_id,"manifest":manifest,"sha256":digest}))
    }
    pub(crate) fn rejected(&self, id: &str, status: u16) -> Result<()> {
        self.append(json!({"stage":"rejected", "id":id, "http_status":status}))
    }
}

/// Keep every version and native multipart ID; partial case histories cannot be
/// flattened into a final namespace manifest without reconciling later mutations.
pub fn inventory(root: &Path) -> Result<Value> {
    let directory = root.join("publication-history");
    if !directory.exists() {
        return Ok(
            json!({"operations":[], "acknowledged":0, "ambiguous":0, "rejected":0, "truncated_journals":[]}),
        );
    }
    require(
        !fs::symlink_metadata(&directory)?.file_type().is_symlink(),
        "refusing symlinked publication history",
    )?;
    let mut operations = BTreeMap::<String, Value>::new();
    let mut truncated_journals = Vec::new();
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    paths.sort();
    for path in paths {
        require(
            fs::symlink_metadata(&path)?.is_file()
                && path.extension().is_some_and(|s| s == "jsonl"),
            "unexpected publication evidence entry",
        )?;
        let bytes = fs::read(&path)?;
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            truncated_journals.push(
                path.file_name()
                    .ok_or("journal lacks filename")?
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        // A process can die during a final append. Never trust an incomplete
        // line, and never let it conceal earlier fsynced ACKs. Keep the raw file.
        for line in bytes
            .split_inclusive(|b| *b == b'\n')
            .filter(|line| line.ends_with(b"\n"))
        {
            let event: Value = serde_json::from_slice(&line[..line.len() - 1])?;
            let id = event["id"]
                .as_str()
                .ok_or("publication event lacks ID")?
                .to_owned();
            match event["stage"].as_str() {
                Some("begin" | "complete") => {}
                Some("attempt") => {
                    require(
                        !operations.contains_key(&id),
                        "duplicate publication attempt ID",
                    )?;
                    operations.insert(id, json!({"attempt":event,"status":"ambiguous_pending"}));
                }
                Some(stage @ ("ack" | "ambiguous" | "rejected")) => {
                    let operation = operations
                        .get_mut(&id)
                        .ok_or("publication outcome lacks attempt")?;
                    require(
                        operation.get("outcome").is_none(),
                        "duplicate publication outcome",
                    )?;
                    operation["status"] = json!(stage);
                    operation["outcome"] = event;
                }
                _ => return Err("unknown publication event stage".into()),
            }
        }
    }
    let counts = |statuses: &[&str]| {
        operations
            .values()
            .filter(|v| v["status"].as_str().is_some_and(|s| statuses.contains(&s)))
            .count()
    };
    Ok(
        json!({"acknowledged":counts(&["ack"]), "ambiguous":counts(&["ambiguous", "ambiguous_pending"]), "rejected":counts(&["rejected"]), "operations":operations.values().collect::<Vec<_>>(), "truncated_journals":truncated_journals }),
    )
}

/// A partial phase may contain durable ACKs missing from a final manifest. Never
/// qualify that namespace using only the older manifest or flatten its mutations.
pub fn require_complete(root: &Path) -> Result<BTreeSet<String>> {
    let mut completed = BTreeSet::new();
    let mut bindings = BTreeMap::<String, BTreeMap<String, String>>::new();
    let directory = root.join("publication-history");
    if !directory.exists() {
        return Ok(completed);
    }
    let report = inventory(root)?;
    require(
        report["ambiguous"] == 0
            && report["truncated_journals"]
                .as_array()
                .is_some_and(|v| v.is_empty()),
        "incomplete publication history: reconcile pending/ambiguous or truncated evidence before verification",
    )?;
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let bytes = fs::read(&path)?;
        let events = bytes
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let begin = events
            .first()
            .ok_or("incomplete publication history: empty journal")?;
        let complete = events.last().ok_or("incomplete publication history")?;
        require(
            begin["stage"] == "begin"
                && complete["stage"] == "complete"
                && begin["run_id"].as_str().is_some()
                && begin["run_id"] == complete["run_id"]
                && begin["phase"] == complete["phase"],
            "incomplete publication history: missing phase completion",
        )?;
        require(
            events
                .iter()
                .filter(|event| event["stage"] == "begin")
                .count()
                == 1
                && events
                    .iter()
                    .filter(|event| event["stage"] == "complete")
                    .count()
                    == 1,
            "invalid publication phase boundaries",
        )?;
        let manifest = match begin["phase"].as_str() {
            Some("seed") => "manifest",
            Some("cases") => "cases-manifest",
            _ => return Err("unknown publication phase".into()),
        };
        require(
            complete["manifest"] == manifest,
            "publication phase manifest name mismatch",
        )?;
        let run_id = begin["run_id"].as_str().ok_or("phase lacks run ID")?;
        let hash = complete["sha256"]
            .as_str()
            .ok_or("phase completion lacks manifest hash")?;
        require(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid publication manifest hash",
        )?;
        bindings
            .entry(manifest.into())
            .or_default()
            .insert(run_id.into(), hash.into());
        require(
            completed.insert(
                begin["run_id"]
                    .as_str()
                    .ok_or("phase lacks run ID")?
                    .to_owned(),
            ),
            "duplicate completed publication run ID",
        )?;
    }
    // Repeated successful case runs replace the mutable manifest. Retain every
    // earlier completed history, but bind the current file to its own run seal.
    for (manifest, runs) in bindings {
        let records: Vec<crate::Record> =
            crate::load(root, &manifest)?.ok_or("completed publication manifest missing")?;
        let run_id = records
            .first()
            .and_then(|r| r.extra.get("publication_run_id"))
            .and_then(Value::as_str)
            .ok_or("manifest publication provenance is missing")?;
        let hash = runs
            .get(run_id)
            .ok_or("manifest publication run is not completed")?;
        require(
            *hash == crate::sha256(&root.join(format!("{manifest}.json")))?,
            "publication manifest differs from completed phase",
        )?;
    }
    Ok(completed)
}
