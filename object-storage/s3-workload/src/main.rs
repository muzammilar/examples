use s3_workload::{
    LocalHttp, Record, Result, archive_oracles, expected, garage_audit, load, proxy_report,
    publication, rustfs_admin, rustfs_audit, save, seaweed_audit, seaweed_bytes,
    workload::{BUCKET, Store},
};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy)]
enum Command {
    Workload(Workload),
    Archive,
    Expected,
    PublicationInventory,
    GarageAudit,
    RustfsAudit,
    RustfsHeal,
    SeaweedAudit,
    SeaweedBytes,
    ProxyAudit,
}

#[derive(Clone, Copy)]
enum Workload {
    CorrectnessSmoke,
    Create,
    Probe,
    Seed,
    Test,
    Verify { fault: bool },
    Benchmark,
    Churn,
    ChurnWriter,
    Drop,
    ConfirmAbsent,
}

const COMMANDS: &[(&str, Command)] = &[
    (
        "correctness-smoke",
        Command::Workload(Workload::CorrectnessSmoke),
    ),
    ("create", Command::Workload(Workload::Create)),
    ("probe", Command::Workload(Workload::Probe)),
    ("seed", Command::Workload(Workload::Seed)),
    ("test", Command::Workload(Workload::Test)),
    (
        "verify",
        Command::Workload(Workload::Verify { fault: true }),
    ),
    ("benchmark", Command::Workload(Workload::Benchmark)),
    ("churn", Command::Workload(Workload::Churn)),
    ("churn-writer", Command::Workload(Workload::ChurnWriter)),
    ("drop", Command::Workload(Workload::Drop)),
    (
        "verify-healthy",
        Command::Workload(Workload::Verify { fault: false }),
    ),
    ("confirm-absent", Command::Workload(Workload::ConfirmAbsent)),
    ("archive", Command::Archive),
    ("expected", Command::Expected),
    ("publication-inventory", Command::PublicationInventory),
    ("garage-audit", Command::GarageAudit),
    ("rustfs-audit", Command::RustfsAudit),
    ("rustfs-heal", Command::RustfsHeal),
    ("seaweed-audit", Command::SeaweedAudit),
    ("seaweed-bytes", Command::SeaweedBytes),
    ("proxy-audit", Command::ProxyAudit),
];

fn usage() -> String {
    let labels = COMMANDS.iter().map(|(label, _)| *label).collect::<Vec<_>>();
    format!("use {}", labels.join("|"))
}

fn audit_snapshot(label: &str, args: &[String]) -> Result<bool> {
    match args {
        [mode] if mode == "snapshot" => Ok(true),
        [mode] if mode == "wait" => Ok(false),
        _ => Err(format!("use {label} snapshot|wait").into()),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = std::env::args().skip(1).collect::<Vec<_>>();
    let (label, args) = cli.split_first().ok_or_else(usage)?;
    let command = COMMANDS
        .iter()
        .find(|(name, _)| *name == label.as_str())
        .map(|(_, command)| *command)
        .ok_or_else(usage)?;
    let root = Path::new("/results");
    let disks = Path::new("/disks");
    let report = match command {
        Command::Workload(action) => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(run_workload(root, action))?,
        Command::Archive => json!({"archive": archive_oracles(root, args)?}),
        Command::Expected => {
            let (entries, required) = expected(root, root.join("churn.jsonl").exists())?;
            json!({"entries": entries, "required": required})
        }
        Command::PublicationInventory => publication::inventory(root)?,
        Command::GarageAudit => garage_audit(root, disks, audit_snapshot(label, args)?)?,
        Command::RustfsAudit => rustfs_audit(root, disks, audit_snapshot(label, args)?)?,
        Command::RustfsHeal => rustfs_admin::heal(root)?,
        Command::SeaweedAudit => seaweed_audit(root, audit_snapshot(label, args)?)?,
        Command::SeaweedBytes => seaweed_bytes::audit(root)?,
        Command::ProxyAudit => {
            if args.len() < 2 {
                return Err(usage().into());
            }
            let csv =
                String::from_utf8(LocalHttp::with_timeout(10)?.get("http://s3:8405/stats;csv")?)?;
            let report = proxy_report(&csv, &args[0], &args[1..])?;
            save(root, "proxy-audit", &report)?;
            report
        }
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn run_workload(root: &Path, action: Workload) -> Result<Value> {
    let store = Store::new(root)?;
    match action {
        Workload::CorrectnessSmoke => store.correctness_smoke().await,
        Workload::Create => {
            store.create().await?;
            Ok(json!({"created":true}))
        }
        Workload::Probe => {
            store.s3.head_bucket().bucket(BUCKET).send().await?;
            let records: Vec<Record> = load(root, "manifest")?.ok_or("missing manifest")?;
            store.get(records.first().ok_or("empty manifest")?).await?;
            Ok(json!({"probe":true}))
        }
        Workload::Seed => store.seed().await,
        Workload::Test => {
            let cases = store.cases().await?;
            let mut report = store.verify(false).await?;
            report["cases"] = cases;
            save(root, "correctness", &report)?;
            Ok(report)
        }
        Workload::Verify { fault } => {
            let report = store.verify(fault).await?;
            save(root, "reconciliation", &report)?;
            Ok(report)
        }
        Workload::Benchmark => store.benchmark().await,
        Workload::Churn => store.churn().await,
        Workload::ChurnWriter => store.churn_writer().await,
        Workload::Drop => store.drop_bucket().await,
        Workload::ConfirmAbsent => store.confirm_absent().await,
    }
}
