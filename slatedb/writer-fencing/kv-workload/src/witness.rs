use crate::corpus::{timestamp_ns, Fixture};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub key: String,
    pub sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub actor: String,
    pub outcome: String,
    pub items: Vec<Item>,
    pub at_ns: u128,
    pub elapsed_us: u64,
    pub detail: Option<String>,
}
pub struct Witness {
    file: File,
}
impl Witness {
    pub fn create(f: &Fixture, actor: &str) -> Result<Self> {
        Ok(Self {
            file: OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(f.directory().join(format!("{actor}.jsonl")))?,
        })
    }
    pub fn record(
        &mut self,
        actor: &str,
        outcome: &str,
        items: Vec<Item>,
        elapsed_us: u64,
        detail: Option<String>,
    ) -> Result<()> {
        let record = Record {
            actor: actor.into(),
            outcome: outcome.into(),
            items,
            at_ns: timestamp_ns(),
            elapsed_us,
            detail,
        };
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        Ok(())
    }
}
pub fn records(f: &Fixture) -> Result<Vec<Record>> {
    let mut result = Vec::new();
    for actor in ["a", "b"] {
        let path = f.directory().join(format!("{actor}.jsonl"));
        if !path.exists() {
            continue;
        }
        let mut reader = BufReader::new(File::open(path)?);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            // A partial last write is not an acknowledgement. Preserve it for diagnosis.
            if !line.ends_with('\n') {
                break;
            }
            result.push(serde_json::from_str(&line)?);
        }
    }
    Ok(result)
}
pub fn inventory(f: &Fixture) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut ack = BTreeMap::new();
    let mut attempted = BTreeMap::new();
    for record in records(f)? {
        for item in record.items {
            if record.outcome == "invoked" {
                attempted.insert(item.key.clone(), item.sha256.clone());
            }
            if record.outcome == "ack" {
                ack.insert(item.key, item.sha256);
            }
        }
    }
    Ok((ack, attempted))
}

pub fn tail(path: &std::path::Path, offset: &mut u64) -> Result<Vec<Record>> {
    use std::io::{Seek, SeekFrom};
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = BufReader::new(File::open(path)?);
    file.seek(SeekFrom::Start(*offset))?;
    let mut result = Vec::new();
    loop {
        let mut line = String::new();
        if file.read_line(&mut line)? == 0 || !line.ends_with('\n') {
            break;
        }
        result.push(serde_json::from_str(&line)?);
        *offset = file.stream_position()?;
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_tail_is_never_an_ack_and_is_revisited() {
        let path = std::env::temp_dir().join(format!(
            "witness-{}-{}.jsonl",
            std::process::id(),
            timestamp_ns()
        ));
        let row = Record {
            actor: "a".into(),
            outcome: "ack".into(),
            items: vec![],
            at_ns: 1,
            elapsed_us: 1,
            detail: None,
        };
        let mut file = File::create(&path).unwrap();
        serde_json::to_writer(&mut file, &row).unwrap();
        file.flush().unwrap();
        let mut offset = 0;
        assert!(tail(&path, &mut offset).unwrap().is_empty());
        assert_eq!(offset, 0);
        file.write_all(b"\n").unwrap();
        file.flush().unwrap();
        assert_eq!(tail(&path, &mut offset).unwrap().len(), 1);
        assert!(tail(&path, &mut offset).unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }
}
