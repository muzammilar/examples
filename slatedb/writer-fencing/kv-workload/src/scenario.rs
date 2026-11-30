use crate::{
    corpus::{save_new, Fixture, ROOT},
    engine, witness,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::File, path::PathBuf};

fn exits(f: &Fixture, actor: &str) -> Result<()> {
    let value: Value = serde_json::from_reader(File::open(
        f.directory().join(format!("{actor}-exit.json")),
    )?)?;
    ensure!(
        value["ExitCode"] == 0 && value["OOMKilled"] == false && value["Running"] == false,
        "Actor {actor} did not finish cleanly"
    );
    Ok(())
}
pub async fn finalize(f: &Fixture, kind: &str) -> Result<()> {
    exits(f, "writer-a")?;
    exits(f, "live-reader")?;
    if kind == "fencing" {
        exits(f, "writer-b")?;
        let proof: Value =
            serde_json::from_reader(File::open(f.directory().join("fenced-a.json"))?)?;
        ensure!(
            proof["native_kind"] == "Closed(Fenced)",
            "Missing native fencing proof"
        );
        ensure!(
            f.directory().join("reader-b-visible.json").exists(),
            "No live independent visibility of successor ACKs"
        );
    } else {
        ensure!(kind == "healthy", "Unexpected scenario kind");
    }
    let (a, b) = {
        let (ack, _) = witness::inventory(f)?;
        (
            ack.keys().filter(|k| k.starts_with("data/a/")).count(),
            ack.keys().filter(|k| k.starts_with("data/b/")).count(),
        )
    };
    ensure!(a > 0, "No original-writer ACKs");
    if kind == "healthy" {
        ensure!(a == f.rows as usize && b == 0, "Healthy corpus incomplete");
    } else {
        ensure!(b == f.rows as usize, "Successor corpus incomplete");
    }
    let readback = engine::verify(f, "final-readback.json").await?;
    save_new(
        f.directory().join("case-status.json"),
        &serde_json::json!({"passed":true,"kind":kind,"a_acknowledged":a,"b_acknowledged":b,"readback":readback,"scope":"Native durable-handle ACKs and body hashes, retained local S3; no physical power-loss or backend HA qualification"}),
    )?;
    Ok(())
}
pub async fn check_all() -> Result<String> {
    let mut digest = Sha256::new();
    let mut count = 0;
    let mut prerequisite_passed = false;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(ROOT)?
        .map(|e| e.map(|x| x.path()))
        .collect::<std::io::Result<_>>()?;
    dirs.sort();
    for directory in dirs {
        if !directory.join("fixture.json").exists() {
            continue;
        }
        let name = directory
            .file_name()
            .context("Case name")?
            .to_str()
            .context("UTF8 case")?;
        let f = Fixture::load(name)?;
        let contract = directory.join("storage-contract.json");
        if !directory.join("a.jsonl").exists() {
            // A failed setup attempt with no database writer is retained, not
            // substituted for a passing prerequisite. A later successful native
            // contract run is still required before database qualification.
            if !contract.exists() && directory.join("case-status.json").exists() {
                digest.update(std::fs::read(directory.join("case-status.json"))?);
                continue;
            }
            let result: Value = serde_json::from_reader(
                File::open(&contract).context("Incomplete prerequisite case")?,
            )?;
            ensure!(
                result["passed"] == true,
                "Failed storage prerequisite must be preserved"
            );
            prerequisite_passed = true;
            digest.update(std::fs::read(contract)?);
            continue;
        }
        let status: Value = serde_json::from_reader(
            File::open(directory.join("case-status.json"))
                .context("Incomplete case; never implicitly finalize it")?,
        )?;
        ensure!(
            status["passed"] == true,
            "Original failed case blocks teardown"
        );
        let report_name = format!("retained-{}.json", crate::corpus::timestamp_ns());
        engine::verify(&f, &report_name).await?;
        for file in ["fixture.json", "a.jsonl", "b.jsonl", "case-status.json"] {
            let path = directory.join(file);
            if path.exists() {
                digest.update(file.as_bytes());
                let mut file = File::open(path)?;
                let mut hash = Sha256::new();
                std::io::copy(&mut file, &mut hash)?;
                digest.update(format!("{:x}", hash.finalize()).as_bytes());
            }
        }
        count += 1;
    }
    ensure!(prerequisite_passed, "No passed native storage prerequisite");
    ensure!(count > 0, "No completed database case to verify");
    Ok(format!("{:x}", digest.finalize()))
}
pub fn fail(f: &Fixture) -> Result<()> {
    let path = f.directory().join("case-status.json");
    if !path.exists() {
        save_new(
            path,
            &serde_json::json!({"passed":false,"reason":"Controller or actor failed; preserve state and logs"}),
        )?;
    }
    Ok(())
}
