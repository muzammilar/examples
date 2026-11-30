use crate::{
    Result, count, directories, field, invalid, journal, named_directories, read, seconds, text,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

#[derive(Default)]
pub struct History {
    ack_versions: BTreeMap<String, u64>,
    ack_times: BTreeMap<String, Value>,
    attempted_versions: BTreeMap<String, BTreeSet<u64>>,
    pending: HashMap<(String, u64), Value>,
    journal_hashes: BTreeMap<String, String>,
    pub operations: u64,
    pub acknowledgements: u64,
    pub last_version: u64,
}

impl History {
    pub fn collect(root: &Path, mode: &str) -> Result<Self> {
        directories(root)?;
        let fixture = read(&root.join("fixture.json"))?;
        let fixture_id = text(&fixture, "id")?;
        if text(&fixture, "mode")? != mode {
            return Err(invalid("results fixture uses a different topology").into());
        }
        let mut cases = Vec::new();
        for case in named_directories(root, "fault-")? {
            let metadata = read(&case.join("case.json"))?;
            if text(&metadata, "fixture_id")? != fixture_id || text(&metadata, "mode")? != mode {
                return Err(
                    invalid("fault history belongs to a different fixture or topology").into(),
                );
            }
            cases.push((count(&metadata, "start_version")?, case));
        }
        cases.sort_by_key(|(version, _)| *version);

        let mut result = Self::default();
        for (_, case) in cases {
            if let Some(hash) = journal(&case.join("writer.jsonl"), |event| result.append(&event))?
            {
                let name = case
                    .file_name()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| invalid("invalid fault case pathname"))?;
                result.journal_hashes.insert(name.to_owned(), hash);
            }
        }
        Ok(result)
    }

    fn append(&mut self, event: &Value) -> Result<()> {
        let stage = text(event, "stage")?;
        if !matches!(stage, "attempt" | "ack" | "ambiguous" | "rejected") {
            return Err(invalid("unknown writer event").into());
        }
        let rows = field(event, "rows")?
            .as_array()
            .filter(|rows| !rows.is_empty())
            .ok_or_else(|| invalid("empty or invalid writer batch"))?;
        if seconds(event, "time")? <= 0.0 {
            return Err(invalid("invalid writer timestamp").into());
        }
        if stage == "attempt" {
            let version = count(&rows[0], "version")?;
            for row in rows {
                if count(row, "version")? != version {
                    return Err(invalid("intent batch has multiple versions").into());
                }
            }
            if !(self.last_version < version && version < 1_000_000_000) {
                return Err(invalid("intent version is not globally increasing").into());
            }
            self.last_version = version;
        }
        for row in rows {
            let key = text(row, "id")?;
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_digit())
                || (key.len() > 1 && key.starts_with('0'))
            {
                return Err(invalid("noncanonical product identity").into());
            }
            let version = count(row, "version")?;
            if version == 0 {
                return Err(invalid("invalid inventory version").into());
            }
            let pair = (key.to_owned(), version);
            if stage == "attempt" {
                if !self
                    .attempted_versions
                    .entry(key.to_owned())
                    .or_default()
                    .insert(version)
                {
                    return Err(invalid("duplicate version intent").into());
                }
                self.pending.insert(pair, row.clone());
                self.operations += 1;
            } else {
                if self.pending.remove(&pair).as_ref() != Some(row) {
                    return Err(invalid("outcome lacks a unique matching intent").into());
                }
                if stage == "ack" {
                    let previous = self.ack_versions.entry(key.to_owned()).or_default();
                    if version <= *previous {
                        return Err(invalid("ACK version regressed").into());
                    }
                    *previous = version;
                    self.ack_times
                        .insert(key.to_owned(), field(event, "time")?.clone());
                    self.acknowledgements += 1;
                }
            }
        }
        Ok(())
    }

    pub fn floor(&self) -> Value {
        json!({
            "ack_versions": self.ack_versions,
            "ack_times": self.ack_times,
            "attempted_versions": self.attempted_versions,
        })
    }

    pub fn receipt(&self) -> Value {
        let mut value = self.floor();
        value["attempted_rows"] = json!(self.operations);
        value["acknowledged_rows"] = json!(self.acknowledgements);
        value["case_journal_sha256"] = json!(self.journal_hashes);
        value
    }
}
