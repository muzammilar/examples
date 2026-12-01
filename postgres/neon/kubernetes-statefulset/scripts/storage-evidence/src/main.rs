//! Verify captured WAL and pageserver progress without querying the cluster.

mod fault;

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn lsn(value: &str) -> Result<u64> {
    let (high, low) = value
        .split_once('/')
        .ok_or("LSN needs two hexadecimal words")?;
    let word = |part: &str| -> Result<u32> {
        if part.is_empty() || part.len() > 8 || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid 32-bit hexadecimal LSN word".into());
        }
        Ok(u32::from_str_radix(part, 16)?)
    };
    Ok((u64::from(word(high)?) << 32) | u64::from(word(low)?))
}

#[derive(Deserialize)]
struct FrozenInput {
    ack_lsns: Vec<String>,
}

fn freeze(input: FrozenInput) -> Result<String> {
    let mut greatest = None;
    for value in input.ack_lsns {
        let position = lsn(&value)?;
        if greatest
            .as_ref()
            .is_none_or(|(current, _)| position > *current)
        {
            greatest = Some((position, value));
        }
    }
    greatest
        .map(|(_, original)| original)
        .ok_or("external writer has no acknowledged WAL position".into())
}

#[derive(Deserialize)]
struct WalProgress {
    flush_lsn: String,
    commit_lsn: String,
}

#[derive(Deserialize)]
struct WalBarrier {
    cutoff: String,
    status: BTreeMap<String, WalProgress>,
}

fn wal_ready(input: WalBarrier) -> Result<bool> {
    let cutoff = lsn(&input.cutoff)?;
    if input
        .status
        .keys()
        .any(|role| !matches!(role.as_str(), "sk0" | "sk1" | "sk2"))
    {
        return Err("unexpected safekeeper in WAL observation".into());
    }
    let mut ready = input.status.len() == 3;
    for state in input.status.values() {
        let flush = lsn(&state.flush_lsn)?;
        let commit = lsn(&state.commit_lsn)?;
        ready &= flush >= cutoff && commit >= cutoff;
    }
    Ok(ready)
}

#[derive(Deserialize)]
struct LsnComparison {
    observed: String,
    cutoff: String,
}

#[derive(Deserialize)]
struct RemoteProgress {
    remote_consistent_lsn: String,
    remote_consistent_lsn_visible: String,
}

#[derive(Deserialize)]
struct Checkpoint {
    targets: BTreeMap<String, String>,
    native_timelines: BTreeMap<String, RemoteProgress>,
}

fn checkpoint(input: Checkpoint) -> Result<Value> {
    if !input.targets.contains_key("timeline")
        || input
            .targets
            .keys()
            .any(|role| !matches!(role.as_str(), "timeline" | "branch"))
        || input.targets.keys().ne(input.native_timelines.keys())
    {
        return Err("checkpoint does not cover the owned parent and any branch".into());
    }
    let mut accepted = BTreeMap::new();
    let mut ready = true;
    for (role, target) in input.targets {
        let state = &input.native_timelines[&role];
        let projected = lsn(&state.remote_consistent_lsn)?;
        let visible = lsn(&state.remote_consistent_lsn_visible)?;
        // A reopened idle timeline can retain a visible generation after its
        // projected upload position resets. Local disk state is not a remote proof.
        let (position, value) = if projected >= visible {
            (projected, &state.remote_consistent_lsn)
        } else {
            (visible, &state.remote_consistent_lsn_visible)
        };
        ready &= position >= lsn(&target)?;
        accepted.insert(role, value);
    }
    Ok(json!({"accepted_upload_lsns": accepted, "ready": ready}))
}

fn run() -> Result<Value> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode] = args.as_slice() else {
        return Err(
            "usage: neon-storage-evidence freeze|wal-ready|lsn-at-least|checkpoint < capture.json"
                .into(),
        );
    };
    let input = io::stdin().lock();
    match mode.as_str() {
        "protocol" => Ok(json!("neon-storage-evidence/1")),
        "source-sha256" => Ok(json!(env!("NEON_STORAGE_SOURCE_SHA256"))),
        "freeze" => Ok(json!(freeze(serde_json::from_reader(input)?)?)),
        "wal-ready" => Ok(json!(wal_ready(serde_json::from_reader(input)?)?)),
        "lsn-at-least" => {
            let evidence: LsnComparison = serde_json::from_reader(input)?;
            Ok(json!(lsn(&evidence.observed)? >= lsn(&evidence.cutoff)?))
        }
        "checkpoint" => checkpoint(serde_json::from_reader(input)?),
        "fault-admit" | "fault-survivors" | "fault-journal" | "fault-report"
        | "fault-recovered" => {
            use io::Read;
            let mut bytes = Vec::new();
            input.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > 64 * 1024 * 1024 || bytes.contains(&0) {
                return Err("invalid or oversized Compose fault request".into());
            }
            fault::check(mode, serde_json::from_slice(&bytes)?)
        }
        _ => Err("unknown Neon storage observation".into()),
    }
}

fn main() -> Result<()> {
    use io::Write;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &run()?)?;
    writeln!(stdout)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsn_requires_two_unsigned_32_bit_words() {
        assert_eq!(lsn("FFFFFFFF/FFFFFFFF").unwrap(), u64::MAX);
        for malformed in ["0/", "+0/1", "0/0x1", "1/0/0", "0/100000000"] {
            assert!(lsn(malformed).is_err(), "{malformed}");
        }
        assert_eq!(
            freeze(FrozenInput {
                ack_lsns: vec!["0/f".into(), "0/F".into()]
            })
            .unwrap(),
            "0/f"
        );
    }

    #[test]
    fn wal_requires_every_owned_safekeeper_to_flush_and_commit() {
        let mut input = json!({"cutoff":"1/5","status":{
            "sk0":{"flush_lsn":"1/7","commit_lsn":"1/6"},
            "sk1":{"flush_lsn":"1/6","commit_lsn":"1/5"},
            "sk2":{"flush_lsn":"1/5","commit_lsn":"1/4"}
        }});
        assert!(!wal_ready(serde_json::from_value(input.clone()).unwrap()).unwrap());
        input["status"]["sk2"]["commit_lsn"] = json!("1/5");
        assert!(wal_ready(serde_json::from_value(input.clone()).unwrap()).unwrap());
        let status = input["status"].as_object_mut().unwrap();
        let foreign = status.remove("sk2").unwrap();
        status.insert("sk3".into(), foreign);
        assert!(wal_ready(serde_json::from_value(input).unwrap()).is_err());
    }

    #[test]
    fn checkpoint_can_use_visible_upload_and_refuses_missing_branch() {
        let mut input = json!({"targets":{"timeline":"1/6","branch":"1/7"}, "native_timelines": {
            "timeline":{"remote_consistent_lsn":"0/0","remote_consistent_lsn_visible":"1/6"},
            "branch":{"remote_consistent_lsn":"1/5","remote_consistent_lsn_visible":"1/5",
                      "disk_consistent_lsn":"2/6"}
        }});
        assert_eq!(
            checkpoint(serde_json::from_value(input.clone()).unwrap()).unwrap(),
            json!({
                "accepted_upload_lsns":{"timeline":"1/6","branch":"1/5"},"ready":false
            })
        );
        input["native_timelines"]
            .as_object_mut()
            .unwrap()
            .remove("branch");
        assert!(checkpoint(serde_json::from_value(input).unwrap()).is_err());
    }
}
