use crate::docker::{Docker, Result, invalid, parse_json};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const LIMIT: u64 = 1024 * 1024;

pub struct Evidence(PathBuf);

impl Evidence {
    pub fn open(root: &Path) -> Result<Self> {
        let path = root.join("results");
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !fs::symlink_metadata(&path)?.is_dir() {
            return Err(invalid("Results must be a real project-owned directory"));
        }
        Ok(Self(path))
    }

    pub fn exists(&self, name: &str) -> Result<bool> {
        match fs::symlink_metadata(self.0.join(name)) {
            Ok(metadata) if metadata.is_file() => Ok(true),
            Ok(_) => Err(invalid(format!("Refusing nonregular evidence {name}"))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn require_new(&self, names: &[&str]) -> Result<()> {
        for name in names {
            if self.exists(name)? {
                return Err(invalid(format!(
                    "Preserve existing {name}; another fresh attempt is refused"
                )));
            }
        }
        Ok(())
    }

    pub fn read<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<T> {
        parse_json(&self.text(name)?)
    }

    fn text(&self, name: &str) -> Result<String> {
        if !self.exists(name)? {
            return Err(invalid(format!("Missing evidence {name}")));
        }
        let mut body = String::new();
        File::open(self.0.join(name))?
            .take(LIMIT + 1)
            .read_to_string(&mut body)?;
        if body.len() as u64 > LIMIT {
            return Err(invalid(format!("Evidence exceeds 1 MiB: {name}")));
        }
        Ok(body)
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        let mut data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
        data.push(b'\n');
        self.write(name, &data)
    }

    pub fn write(&self, name: &str, data: &[u8]) -> Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(&self.0)?;
        staged.write_all(data)?;
        staged.as_file().sync_all()?;
        staged
            .persist_noclobber(self.0.join(name))
            .map_err(|error| error.error)?;
        Ok(())
    }

    pub fn acknowledged(&self, expected: u32, allow_repair: bool) -> Result<()> {
        #[derive(Deserialize)]
        struct Seed {
            acked_rows: u32,
        }
        #[derive(Deserialize)]
        struct Journal {
            stage: String,
            rows: u32,
            at: String,
        }

        let seed: Seed = self.read("seed.json")?;
        if seed.acked_rows != expected {
            return Err(invalid("Original ACK count differs from the fixture"));
        }
        let journal = self.text("ack-journal.jsonl")?;
        let mut entries = journal.lines();
        let mut last_time = None;
        for stage in ["attempt", "ack"] {
            let line = entries
                .next()
                .ok_or_else(|| invalid("Missing attempt or ACK in journal"))?;
            let entry: Journal = parse_json(line)?;
            let at = crate::docker::time(&entry.at)?;
            if entry.stage != stage
                || entry.rows != expected
                || last_time.is_some_and(|previous| at < previous)
            {
                return Err(invalid(
                    "Journal does not prove this fixture's original ACKs",
                ));
            }
            last_time = Some(at);
        }
        if let Some(attempt) = entries.next() {
            let attempt: Journal = parse_json(attempt)?;
            let ack: Journal = entries
                .next()
                .map(parse_json)
                .transpose()?
                .ok_or_else(|| invalid("Repair attempt has no ACK"))?;
            let attempted_at = crate::docker::time(&attempt.at)?;
            if !allow_repair
                || attempt.stage != "manual-repair-attempt"
                || ack.stage != "manual-repair-ack"
                || attempt.rows > expected
                || attempt.rows != ack.rows
                || entries.next().is_some()
                || last_time.is_some_and(|previous| attempted_at < previous)
                || crate::docker::time(&ack.at)? < attempted_at
            {
                return Err(invalid("Repair journal differs from the fixture"));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub struct Readback {
    pub expected_rows: u32,
    observed_rows: u32,
    pub missing_rows: u32,
    missing_ids: Vec<u32>,
    pub wrong: u64,
    pub duplicates: u64,
}

impl Readback {
    pub fn passed(&self) -> bool {
        self.missing_rows == 0 && self.wrong == 0 && self.duplicates == 0
    }

    pub fn verify(docker: &Docker, expected: u32) -> Result<Self> {
        let args = ["run", "--rm", "-T", "wal-workload", "verify-stdout"];
        let output = docker.run(true, &args, Duration::from_secs(180))?;
        let rows: Self = parse_json(output.stdout.trim()).map_err(|error| {
            invalid(format!(
                "Verifier did not emit fresh readback ({}): {error}; {}",
                output.status,
                output.stderr.trim()
            ))
        })?;
        let expected_status = if rows.passed() { 0 } else { 1 };
        if output.status.code() != Some(expected_status)
            || rows.expected_rows != expected
            || rows.observed_rows.checked_add(rows.missing_rows) != Some(expected)
            || rows.missing_ids.len() != rows.missing_rows as usize
            || rows.missing_ids.iter().any(|id| *id >= expected)
            || rows.missing_ids.windows(2).any(|ids| ids[0] >= ids[1])
        {
            return Err(invalid(
                "Verifier exit status or row accounting differs from fresh evidence",
            ));
        }
        Ok(rows)
    }
}
