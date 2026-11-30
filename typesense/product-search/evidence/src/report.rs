use crate::{
    Result, count, directories, field, history::History, invalid, journal, mode, named_directories,
    read, seconds, text, traffic,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

const DIMENSIONS: u64 = 384;

pub fn validate_proof(fixture: &Value, floor: &Value, proof: &Value, rows: &[u64]) -> Result<()> {
    let shape = mode(text(fixture, "mode")?)?;
    let copies = if shape == "single" { 1 } else { 3 };
    let groups = if shape == "sharded" { 3 } else { 1 };
    let endpoints: BTreeSet<_> = (1..=copies * groups)
        .map(|i| format!("http://ts{i}:8108"))
        .collect();
    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(floor)?));
    if field(proof, "fixture_id")? != field(fixture, "id")?
        || text(proof, "mode")? != shape
        || field(proof, "fixture_sha256")? != field(fixture, "corpus_sha256")?
        || text(proof, "acknowledgement_floor_sha256")? != digest
        || seconds(proof, "finished_at")? <= 0.0
        || rows.len() != groups
    {
        return Err(
            invalid("proof is stale or does not cover this fixture/topology/history").into(),
        );
    }
    for key in ["native_before", "native_after", "copies"] {
        let observed: BTreeSet<_> = field(proof, key)?
            .as_object()
            .ok_or_else(|| invalid("expected endpoint observations"))?
            .keys()
            .cloned()
            .collect();
        if observed != endpoints {
            return Err(invalid("proof does not cover the exact topology").into());
        }
    }
    let mut total = 0u64;
    for (shard, &expected_rows) in rows.iter().enumerate() {
        let watermark = count(field(proof, "committed_watermarks")?, &shard.to_string())?;
        for phase in ["native_before", "native_after"] {
            let mut leaders = 0;
            for node in 1..=copies {
                let peer = format!("http://ts{}:8108", shard * 3 + node);
                let state = field(field(proof, phase)?, &peer)?;
                let role = text(state, "state")?;
                leaders += usize::from(role == "LEADER");
                if count(state, "shard")? != shard as u64
                    || !matches!(role, "LEADER" | "FOLLOWER")
                    || count(state, "committed_index")? < watermark
                    || (phase == "native_before" && count(state, "queued_writes")? != 0)
                {
                    return Err(invalid("native witness does not establish catch-up").into());
                }
            }
            if leaders != 1 {
                return Err(invalid("native witness lacks exactly one leader per group").into());
            }
        }
        let coordinates = expected_rows
            .checked_mul(DIMENSIONS)
            .ok_or_else(|| invalid("coordinate count overflow"))?;
        for node in 1..=copies {
            let peer = format!("http://ts{}:8108", shard * 3 + node);
            let observed = field(field(proof, "copies")?, &peer)?;
            if count(observed, "shard")? != shard as u64
                || count(observed, "rows")? != expected_rows
                || count(observed, "vector_coordinates")? != coordinates
            {
                return Err(invalid("copy proof row, coordinate or shard counts differ").into());
            }
            for defect in [
                "missing_ids",
                "stale_versions",
                "wrong_payloads",
                "misplaced_ids",
            ] {
                if count(observed, defect)? != 0 {
                    return Err(invalid(
                        "copy proof contains missing, stale, corrupt or misplaced data",
                    )
                    .into());
                }
            }
            total = total
                .checked_add(expected_rows)
                .ok_or_else(|| invalid("row count overflow"))?;
        }
    }
    if count(proof, "rows_checked")? != total
        || total.checked_mul(DIMENSIONS) != Some(count(proof, "vector_coordinates_checked")?)
    {
        return Err(invalid("copy proof totals are inconsistent").into());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Product {
    tenant: u64,
}

fn corpus_counts(path: &Path, fixture: &Value, sharded: bool) -> Result<Vec<u64>> {
    directories(
        path.parent()
            .ok_or_else(|| invalid("missing corpus directory"))?,
    )?;
    let mut rows = vec![0; if sharded { 3 } else { 1 }];
    let hash = journal(path, |product: Product| {
        rows[if sharded {
            (product.tenant % 3) as usize
        } else {
            0
        }] += 1;
        Ok(())
    })?
    .ok_or_else(|| invalid("missing prepared products corpus"))?;
    if hash != text(field(fixture, "corpus_sha256")?, "products.jsonl")? {
        return Err(invalid("prepared products differ from the fixture corpus hash").into());
    }
    Ok(rows)
}

fn read_lags(case: &Path, metadata: &Value) -> Result<Value> {
    let before;
    let (commands, from_container) =
        if let Some(commands) = metadata.get("native_commands").filter(|v| !v.is_null()) {
            (commands, false)
        } else {
            before = read(&case.join("before.json"))?;
            (&before, true)
        };
    let mut result = Map::new();
    for (name, value) in commands
        .as_object()
        .ok_or_else(|| invalid("expected commands for fault peers"))?
    {
        let args = if from_container {
            field(field(value, "Config")?, "Cmd")?
        } else {
            value
        };
        let mut lag = 1000;
        for arg in args
            .as_array()
            .ok_or_else(|| invalid("expected argument list"))?
        {
            if let Some(value) = arg
                .as_str()
                .ok_or_else(|| invalid("expected argument string"))?
                .strip_prefix("--healthy-read-lag=")
            {
                lag = value.parse::<i64>()?;
                break;
            }
        }
        result.insert(name.clone(), json!(lag));
    }
    Ok(Value::Object(result))
}

fn case_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("invalid recorded case name").into())
}

pub fn reduce(root: &Path, selected: &str, corpus: &Path) -> Result<Value> {
    directories(root)?;
    let fixture = read(&root.join("fixture.json"))?;
    let history = History::collect(root, selected)?;
    let proof = read(&root.join("replica-proof.json"))?;
    let rows = corpus_counts(corpus, &fixture, selected == "sharded")?;
    validate_proof(&fixture, &history.floor(), &proof, &rows)?;
    let mut cases = Vec::new();
    let mut all_passed = true;
    for case in named_directories(root, "fault-")? {
        let metadata = read(&case.join("case.json"))?;
        if field(&metadata, "fixture_id")? != field(&fixture, "id")? {
            return Err(invalid("fault history mixes fixtures").into());
        }
        let status = read(&case.join("status.json"))?;
        all_passed &= field(&status, "passed")?
            .as_bool()
            .ok_or_else(|| invalid("expected fault verdict boolean"))?;
        cases.push(json!({
            "case": case_name(&case)?, "kind": field(&metadata, "kind")?,
            "shard": field(&metadata, "shard")?, "target": field(&metadata, "target")?,
            "status": status, "healthy_read_lag_by_node": read_lags(&case, &metadata)?,
            "traffic": traffic::summarize(&case)?,
        }));
    }
    let mut reopens = Vec::new();
    for case in named_directories(root, "reopen-")? {
        let recovery = case.join("eventual-recovery.json");
        reopens.push(json!({
            "case": case_name(&case)?, "result": read(&case.join("result.json"))?,
            "eventual_recovery": if recovery.try_exists()? { read(&recovery)? } else { Value::Null },
        }));
    }
    let report = json!({
        "fixture_id": field(&fixture, "id")?, "mode": selected,
        "acknowledged_rows": history.acknowledgements, "attempted_rows": history.operations,
        "rows_checked": field(&proof, "rows_checked")?,
        "vector_coordinates_checked": field(&proof, "vector_coordinates_checked")?,
        "all_recorded_fault_cases_passed": !cases.is_empty() && all_passed,
        "cases": cases, "reopen_cases": reopens,
        "limits": "Local API copy proof; single Docker host; rate-limited faults are not a capacity benchmark. Failed experiments remain failed.",
    });
    Ok(json!({"history": history.receipt(), "report": report}))
}
