use crate::{
    corpus::{save_new, Fixture},
    storage::store,
};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use object_store::{path::Path, ObjectStoreExt, PutMode, PutOptions, UpdateVersion};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::time::sleep;

const ROUNDS: usize = 20;
#[derive(Serialize, Deserialize)]
struct Version {
    e_tag: Option<String>,
    version: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Trial {
    round: usize,
    operation: String,
    actor: String,
    success: bool,
    started_ns: u128,
    ended_ns: u128,
}
fn key(f: &Fixture, kind: &str, i: usize) -> Path {
    Path::from(format!("contract/{}/{kind}/{i}", f.run))
}
pub async fn worker(f: &Fixture, actor: &str) -> Result<()> {
    ensure!(matches!(actor, "a" | "b"), "Unknown contract actor");
    let client = store()?;
    let versions: Vec<Version> =
        serde_json::from_reader(File::open(f.directory().join("contract-versions.json"))?)?;
    let mut results = Vec::new();
    for (i, version) in versions.into_iter().enumerate() {
        save_new(
            f.directory().join(format!("contract-ready-{i}-{actor}")),
            &true,
        )?;
        let other = if actor == "a" { "b" } else { "a" };
        let until = Instant::now() + Duration::from_secs(30);
        while !f
            .directory()
            .join(format!("contract-ready-{i}-{other}"))
            .exists()
        {
            ensure!(Instant::now() < until, "Contract barrier timeout");
            sleep(Duration::from_millis(1)).await;
        }
        for (operation, mode) in [
            (
                "update",
                PutMode::Update(UpdateVersion {
                    e_tag: version.e_tag.clone(),
                    version: version.version.clone(),
                }),
            ),
            ("create", PutMode::Create),
        ] {
            let started_ns = crate::corpus::timestamp_ns();
            let result = client
                .put_opts(
                    &key(f, operation, i),
                    Bytes::from(actor.to_owned()).into(),
                    PutOptions {
                        mode,
                        ..Default::default()
                    },
                )
                .await;
            let success = match result {
                Ok(_) => true,
                Err(
                    object_store::Error::Precondition { .. }
                    | object_store::Error::AlreadyExists { .. },
                ) => false,
                Err(e) => return Err(e.into()),
            };
            results.push(Trial {
                round: i,
                operation: operation.into(),
                actor: actor.into(),
                success,
                started_ns,
                ended_ns: crate::corpus::timestamp_ns(),
            });
        }
    }
    println!("{}", serde_json::to_string(&results)?);
    Ok(())
}
pub async fn run(f: &Fixture) -> Result<()> {
    let client = store()?;
    let mut versions = Vec::new();
    for i in 0..ROUNDS {
        let r = client
            .put_opts(
                &key(f, "update", i),
                Bytes::from_static(b"seed").into(),
                PutOptions {
                    mode: PutMode::Create,
                    ..Default::default()
                },
            )
            .await?;
        versions.push(Version {
            e_tag: r.e_tag,
            version: r.version,
        });
    }
    save_new(f.directory().join("contract-versions.json"), &versions)?;
    let exe = std::env::current_exe()?;
    let spawn = |actor: &str| {
        Command::new(&exe)
            .args(["contract-worker", &f.run, actor])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
    };
    let a = spawn("a")?;
    let b = spawn("b")?;
    let a = a.wait_with_output()?;
    let b = b.wait_with_output()?;
    ensure!(
        a.status.success() && b.status.success(),
        "Independent contract processes failed"
    );
    let mut trials: Vec<Trial> = serde_json::from_slice(&a.stdout)?;
    trials.extend(serde_json::from_slice::<Vec<Trial>>(&b.stdout)?);
    for (i, version) in versions.iter().enumerate() {
        for operation in ["update", "create"] {
            let rows: Vec<_> = trials
                .iter()
                .filter(|t| t.round == i && t.operation == operation)
                .collect();
            ensure!(
                rows.len() == 2 && rows.iter().filter(|t| t.success).count() == 1,
                "Exactly one conditional {operation} must win round {i}"
            );
            let winner = rows
                .iter()
                .find(|t| t.success)
                .context("No conditional winner")?;
            let body = client.get(&key(f, operation, i)).await?.bytes().await?;
            ensure!(
                body == winner.actor.as_bytes(),
                "Conditional winner body differs"
            );
        }
        let stale = client
            .put_opts(
                &key(f, "update", i),
                Bytes::from_static(b"stale").into(),
                PutOptions {
                    mode: PutMode::Update(UpdateVersion {
                        e_tag: version.e_tag.clone(),
                        version: version.version.clone(),
                    }),
                    ..Default::default()
                },
            )
            .await;
        ensure!(
            matches!(stale, Err(object_store::Error::Precondition { .. })),
            "Stale object version was not rejected"
        );
    }
    save_new(
        f.directory().join("storage-contract.json"),
        &serde_json::json!({"passed":true,"independent_processes":2,"rounds":ROUNDS,"conditional_create_winners":ROUNDS,"conditional_update_winners":ROUNDS,"stale_updates_rejected":ROUNDS,"trials":trials,"scope":"Two separate native S3 clients/processes; no claim of exhaustive linearizability or physical durability"}),
    )?;
    Ok(())
}
