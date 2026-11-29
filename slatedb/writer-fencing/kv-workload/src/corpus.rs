use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub const ROOT: &str = "/journal/cases";
#[derive(Clone, Serialize, Deserialize)]
pub struct Fixture {
    pub run: String,
    pub rows: u64,
    pub payload_bytes: usize,
    pub batch_size: u64,
    pub seed: u64,
    pub schema: String,
}
impl Fixture {
    pub fn directory(&self) -> PathBuf {
        PathBuf::from(ROOT).join(&self.run)
    }
    pub fn load(run: &str) -> Result<Self> {
        ensure!(
            run.starts_with("run-")
                && run.len() > 4
                && run[4..].bytes().all(|x| x.is_ascii_digit()),
            "Invalid run ID"
        );
        let f: Self = serde_json::from_reader(File::open(
            PathBuf::from(ROOT).join(run).join("fixture.json"),
        )?)?;
        ensure!(
            f.run == run
                && f.rows > 0
                && f.batch_size > 0
                && (64..=1024 * 1024).contains(&f.payload_bytes),
            "Invalid fixture"
        );
        Ok(f)
    }
    pub fn create(rows: u64, payload_bytes: usize, batch_size: u64) -> Result<Self> {
        ensure!(
            rows > 0 && batch_size > 0 && (64..=1024 * 1024).contains(&payload_bytes),
            "Invalid corpus limits"
        );
        let run = format!("run-{}", timestamp_ns());
        let f = Self {
            run,
            rows,
            payload_bytes,
            batch_size,
            seed: 20261128,
            schema: "slatedb-kv-v1-half-compressible".into(),
        };
        std::fs::create_dir_all(f.directory())?;
        save_new(f.directory().join("fixture.json"), &f)?;
        Ok(f)
    }
    pub fn key(&self, actor: &str, id: u64) -> String {
        format!("data/{actor}/{id:016x}")
    }
    pub fn value(&self, actor: &str, id: u64) -> Vec<u8> {
        let label = format!("seed={};actor={actor};id={id};", self.seed);
        let mut value = vec![0; self.payload_bytes];
        if id.is_multiple_of(2) {
            for (i, v) in value.iter_mut().enumerate() {
                *v = label.as_bytes()[i % label.len()];
            }
        } else {
            for (n, block) in value.chunks_mut(32).enumerate() {
                let digest = Sha256::digest(format!("{label}block={n}"));
                block.copy_from_slice(&digest[..block.len()]);
            }
        }
        value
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
