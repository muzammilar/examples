use crate::corpus::{timestamp_ns, Fixture};
use anyhow::{ensure, Result};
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
pub fn inventory(f: &Fixture) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut ack = BTreeMap::new();
    let mut attempted = BTreeMap::new();
    for actor in ["a", "b"] {
        let mut offset = 0;
        tail(
            &f.directory().join(format!("{actor}.jsonl")),
            &mut offset,
            |record| {
                ensure!(
                    record.actor == actor,
                    "Witness actor differs from the journal"
                );
                for item in record.items {
                    ensure!(
                        crate::limits::valid_key(&item.key, actor, f.rows),
                        "Witness key {} is outside the canonical {} corpus of {} rows",
                        item.key,
                        actor,
                        f.rows
                    );
                    match record.outcome.as_str() {
                        "invoked" => ensure!(
                            attempted.insert(item.key, item.sha256).is_none(),
                            "Duplicate invoked witness key"
                        ),
                        "ack" => ensure!(
                            attempted.get(&item.key) == Some(&item.sha256)
                                && ack.insert(item.key, item.sha256).is_none(),
                            "Duplicate ACK or ACK without matching witness intent"
                        ),
                        _ => {}
                    }
                }
                Ok(())
            },
        )?;
    }
    Ok((ack, attempted))
}

pub fn tail(
    path: &std::path::Path,
    offset: &mut u64,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut file = BufReader::new(file);
    file.seek(SeekFrom::Start(*offset))?;
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = file.read_line(&mut line)?;
        // A partial last write remains unread until its terminating newline.
        if bytes == 0 || !line.ends_with('\n') {
            break;
        }
        visit(serde_json::from_str(&line)?)?;
        *offset += bytes as u64;
    }
    Ok(())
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
        let mut read = Vec::new();
        let mut receive = |r| {
            read.push(r);
            Ok(())
        };
        tail(&path, &mut offset, &mut receive).unwrap();
        assert_eq!(offset, 0);
        file.write_all(b"\n").unwrap();
        file.flush().unwrap();
        tail(&path, &mut offset, &mut receive).unwrap();
        let end = offset;
        tail(&path, &mut offset, &mut receive).unwrap();
        assert_eq!(offset, end);
        assert_eq!(read.len(), 1);
        std::fs::remove_file(path).unwrap();
    }
}
