use s3_workload::{
    LocalHttp, Record, Result, archive_oracles, expected, load, proxy_report, rustfs_audit, save,
    seaweed_audit, workload::Store,
};
use std::path::Path;
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let root = Path::new("/results");
    let report = match args.first().map(String::as_str) {
        Some("garage-audit") => { s3_workload::require(args.len() == 2 && ["snapshot", "wait"].contains(&args[1].as_str()), "use garage-audit snapshot|wait")?; s3_workload::garage_audit(root, Path::new("/disks"), args[1] == "snapshot")? }
        Some("seaweed-bytes") => s3_workload::seaweed_bytes::audit(root)?,
        Some("rustfs-heal") => s3_workload::rustfs_admin::heal(root)?,
        Some("publication-inventory") => s3_workload::publication::inventory(root)?,
        Some("archive") => { let path = archive_oracles(root, &args[1..])?; serde_json::json!({"archive": path}) }
        Some("expected") => { let (entries, required) = expected(root, root.join("churn.jsonl").exists())?; serde_json::json!({"entries": entries, "required": required}) }
        Some("rustfs-audit") => { s3_workload::require(args.len() == 2 && ["snapshot", "wait"].contains(&args[1].as_str()), "use rustfs-audit snapshot|wait")?; rustfs_audit(root, Path::new("/disks"), args[1] == "snapshot")? }
        Some("seaweed-audit") => { s3_workload::require(args.len() == 2 && ["snapshot", "wait"].contains(&args[1].as_str()), "use seaweed-audit snapshot|wait")?; seaweed_audit(root, args[1] == "snapshot")? }
        Some("proxy-audit") if args.len() >= 3 => { let csv = String::from_utf8(LocalHttp::with_timeout(10)?.get("http://s3:8405/stats;csv")?)?; let report = proxy_report(&csv, &args[1], &args[2..])?; save(root, "proxy-audit", &report)?; report }
        Some(action @ ("create" | "probe" | "seed" | "test" | "verify" | "benchmark" | "churn" | "drop" | "correctness-smoke" | "verify-healthy" | "confirm-absent")) => {
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?.block_on(async {
                let store = Store::new(root)?;
                match action {
                    "correctness-smoke" => store.correctness_smoke().await,
                    "create" => { store.create().await?; Ok(serde_json::json!({"created":true})) }
                    "probe" => { store.s3.head_bucket().bucket("lab-objects").send().await?; let records: Vec<Record> = load(root, "manifest")?.ok_or("missing manifest")?; store.get(records.first().ok_or("empty manifest")?).await?; Ok(serde_json::json!({"probe":true})) }
                    "seed" => store.seed().await,
                    "test" => { let cases = store.cases().await?; let mut report = store.verify(false).await?; report["cases"] = cases; save(root, "correctness", &report)?; Ok(report) }
                    "confirm-absent" => store.confirm_absent().await,
                    "verify-healthy" => { let report = store.verify(false).await?; save(root, "reconciliation", &report)?; Ok(report) }
                    "verify" => { let report = store.verify(true).await?; save(root, "reconciliation", &report)?; Ok(report) }
                    "benchmark" => store.benchmark().await,
                    "churn" => store.churn().await,
                    "drop" => store.drop_bucket().await,
                    _ => unreachable!(),
                }
            })?
        }
        _ => return Err("use correctness-smoke|create|probe|seed|test|verify|benchmark|churn|drop|verify-healthy|archive|expected|publication-inventory|rustfs-audit|seaweed-audit|proxy-audit".into()),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
