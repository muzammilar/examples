use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Fixture {
    pub run: String,
    pub objects: u64,
    pub payload_bytes: usize,
    pub seed: u64,
}
impl Fixture {
    pub fn directory(&self) -> PathBuf {
        PathBuf::from("/journal/cases").join(&self.run)
    }
    pub fn load(run: &str) -> Result<Self> {
        ensure!(
            run.starts_with("run-")
                && run.len() > 4
                && run[4..].bytes().all(|b| b.is_ascii_digit()),
            "Invalid run ID"
        );
        let f: Self = serde_json::from_reader(File::open(
            PathBuf::from("/journal/cases")
                .join(run)
                .join("fixture.json"),
        )?)?;
        ensure!(
            f.run == run
                && (1..=10000).contains(&f.objects)
                && (64..=4 * 1024 * 1024).contains(&f.payload_bytes),
            "Invalid fixture"
        );
        Ok(f)
    }
    pub fn create(objects: u64, payload_bytes: usize) -> Result<Self> {
        ensure!(
            (1..=10000).contains(&objects) && (64..=4 * 1024 * 1024).contains(&payload_bytes),
            "Invalid corpus limits"
        );
        let f = Self {
            run: format!("run-{}", timestamp_ns()),
            objects,
            payload_bytes,
            seed: 20261128,
        };
        std::fs::create_dir_all(f.directory())?;
        save_new(f.directory().join("fixture.json"), &f)?;
        Ok(f)
    }
    pub fn key(&self, id: u64) -> String {
        format!("cases/{}/object-{id:016x}", self.run)
    }
    pub fn value(&self, id: u64, size: usize) -> Vec<u8> {
        let label = format!("seed={};object={id};", self.seed);
        let mut bytes = vec![0; size];
        if id.is_multiple_of(2) {
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = label.as_bytes()[i % label.len()];
            }
        } else {
            for (n, chunk) in bytes.chunks_mut(32).enumerate() {
                let digest = Sha256::digest(format!("{label}block={n}"));
                chunk.copy_from_slice(&digest[..chunk.len()]);
            }
        }
        bytes
    }
}
pub fn timestamp_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos()
}
pub fn hash(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}
pub fn save_new(path: PathBuf, value: &impl Serialize) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Item {
    pub key: String,
    pub bytes: usize,
    pub sha256: String,
}
#[derive(Serialize, Deserialize)]
pub struct Record {
    pub outcome: String,
    pub at_ns: u128,
    pub elapsed_us: u64,
    pub item: Item,
    pub error: Option<String>,
}
pub fn record(
    file: &mut File,
    outcome: &str,
    item: &Item,
    elapsed_us: u64,
    error: Option<String>,
) -> Result<()> {
    let row = Record {
        outcome: outcome.into(),
        at_ns: timestamp_ns(),
        elapsed_us,
        item: item.clone(),
        error,
    };
    serde_json::to_writer(&mut *file, &row)?;
    file.write_all(b"\n")?;
    file.sync_data()?;
    Ok(())
}
pub fn tail(path: &std::path::Path, offset: &mut u64) -> Result<Vec<Record>> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = BufReader::new(File::open(path)?);
    file.seek(SeekFrom::Start(*offset))?;
    let mut rows = Vec::new();
    loop {
        let mut line = String::new();
        if file.read_line(&mut line)? == 0 || !line.ends_with('\n') {
            break;
        }
        rows.push(serde_json::from_str(&line)?);
        *offset = file.stream_position()?;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_ack_is_revisited_not_accepted() {
        let path = std::env::temp_dir().join(format!(
            "ozone-tail-{}-{}.jsonl",
            std::process::id(),
            timestamp_ns()
        ));
        let item = Item {
            key: "key".into(),
            bytes: 1,
            sha256: hash(b"x"),
        };
        let row = Record {
            outcome: "ack".into(),
            at_ns: 1,
            elapsed_us: 2,
            item,
            error: None,
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        serde_json::to_writer(&mut file, &row).unwrap();
        file.sync_all().unwrap();
        let mut offset = 0;
        assert!(tail(&path, &mut offset).unwrap().is_empty());
        assert_eq!(offset, 0);
        file.write_all(b"\n").unwrap();
        file.sync_all().unwrap();
        assert_eq!(tail(&path, &mut offset).unwrap().len(), 1);
        assert!(tail(&path, &mut offset).unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }
}
