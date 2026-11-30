use crate::{JournalTail, Result, iso_time, replay};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Request {
    journal: PathBuf,
    at: Option<String>,
    reconciliation: Option<Reconciliation>,
}

#[derive(Deserialize)]
struct Reconciliation {
    acknowledged: u64,
    observed_attempted: u64,
    missing_acknowledged: u64,
    wrong_values: u64,
    duplicates: u64,
}

struct Acknowledgement {
    row: Value,
    at: i64,
    count: u64,
}

fn acknowledged(journal: &Path, mode: &str) -> Result<Vec<Acknowledgement>> {
    let mut acknowledgements = Vec::new();
    if mode == "after"
        && fs::symlink_metadata(journal).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        return Ok(acknowledgements);
    }
    let mut seen = HashSet::new();
    let tail = if mode == "final" {
        JournalTail::RequireNewline
    } else {
        JournalTail::Ignore
    };
    replay(journal, tail, |row: Value| {
        let stage = row["stage"].as_str().ok_or("missing journal stage")?;
        if stage != "ack" {
            return Ok(());
        }
        let count = row["count"]
            .as_u64()
            .filter(|&value| value > 0)
            .ok_or("invalid acknowledged batch count")?;
        let first = row["first"]
            .as_u64()
            .ok_or("missing acknowledged batch ID")?;
        if !seen.insert(first) {
            return Err("duplicate acknowledged batch ID".into());
        }
        let at = iso_time(row["at"].as_str().ok_or("missing acknowledgement time")?)?;
        acknowledgements.push(Acknowledgement { row, at, count });
        Ok(())
    })?;
    Ok(acknowledgements)
}

fn total(rows: impl IntoIterator<Item = u64>) -> Result<u64> {
    rows.into_iter().try_fold(0_u64, |acc, count| {
        acc.checked_add(count)
            .ok_or("acknowledged row count overflow".into())
    })
}

pub fn evaluate(mode: &str, input: Value) -> Result<Value> {
    let request: Request = serde_json::from_value(input)?;
    let rows = acknowledged(&request.journal, mode)?;
    let boundary = request.at.as_deref().map(iso_time).transpose()?;

    match mode {
        "after" => Ok(json!(
            rows.iter()
                .filter(|row| boundary.is_none_or(|time| row.at > time))
                .map(|row| &row.row)
                .collect::<Vec<_>>()
        )),
        "wal-minority" => {
            let stopped = boundary.ok_or("missing WAL stop time")?;
            if !rows.iter().any(|row| row.at <= stopped) {
                return Err("WAL outage journal lacks an acknowledged baseline".into());
            }
            let cutoff = stopped + 10_000_000;
            let count = total(
                rows.iter()
                    .filter(|row| row.at > cutoff)
                    .map(|row| row.count),
            )?;
            Ok(json!(count))
        }
        "final" => {
            let injected = boundary.ok_or("missing operation time")?;
            let first = rows
                .iter()
                .find(|row| row.at >= injected)
                .ok_or("no acknowledged batch after operation started")?;
            let count = total(rows.iter().map(|row| row.count))?;
            let reconciliation = request
                .reconciliation
                .ok_or("missing final reconciliation")?;
            if count != reconciliation.acknowledged
                || reconciliation.observed_attempted < count
                || reconciliation.missing_acknowledged != 0
                || reconciliation.wrong_values != 0
                || reconciliation.duplicates != 0
            {
                return Err("final reconciliation differs from acknowledged journal".into());
            }
            Ok(json!({
                "acknowledged_rows": count,
                "first_ack_after_injection_seconds": (first.at - injected) as f64 / 1_000_000.0,
            }))
        }
        _ => Err("unknown acknowledgement observation".into()),
    }
}
