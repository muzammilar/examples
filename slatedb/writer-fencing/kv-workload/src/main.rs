mod contract;
mod corpus;
mod engine;
mod limits;
mod scenario;
mod storage;
mod witness;

use anyhow::{bail, Context, Result};
use corpus::{save_new, Fixture};
use futures::TryStreamExt;
use object_store::path::Path;

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("source") => print!("{}", std::fs::read_to_string("/source.sha256")?),
        Some("init") => {
            let rows = args.get(1).context("rows")?.parse()?;
            let size = args.get(2).context("payload bytes")?.parse()?;
            let batch = args.get(3).context("batch size")?.parse()?;
            println!("{}", Fixture::create(rows, size, batch)?.run);
        }
        Some("writer") => {
            let f = Fixture::load(args.get(1).context("run")?)?;
            engine::writer(
                &f,
                args.get(2).context("actor")?,
                args.get(3).is_some_and(|x| x == "stay"),
            )
            .await?;
        }
        Some("watch") => {
            engine::watch(&Fixture::load(args.get(1).context("run")?)?).await?;
        }
        Some("verify") => {
            let f = Fixture::load(args.get(1).context("run")?)?;
            let name = format!("verify-{}.json", corpus::timestamp_ns());
            println!("{}", engine::verify(&f, &name).await?);
        }
        Some("contract") => {
            contract::run(&Fixture::load(args.get(1).context("run")?)?).await?;
        }
        Some("contract-worker") => {
            contract::worker(
                &Fixture::load(args.get(1).context("run")?)?,
                args.get(2).context("actor")?,
            )
            .await?;
        }
        Some("finalize") => {
            scenario::finalize(
                &Fixture::load(args.get(1).context("run")?)?,
                args.get(2).context("scenario kind")?,
            )
            .await?;
        }
        Some("check-all") => {
            println!("{}", scenario::check_all().await?);
        }
        Some("fail") => {
            scenario::fail(&Fixture::load(args.get(1).context("run")?)?)?;
        }
        Some("stats") => {
            let f = Fixture::load(args.get(1).context("run")?)?;
            let client = storage::store()?;
            let prefix = Path::from(format!("db/{}", f.run));
            let (objects, bytes) = client
                .list(Some(&prefix))
                .try_fold((0u64, 0u64), |(count, bytes), object| async move {
                    Ok((count + 1, bytes + object.size))
                })
                .await?;
            let value = serde_json::json!({"objects":objects,"object_bytes":bytes,"scope":"All objects under this database prefix, including WAL/manifests/SST/checkpoints/GC backlog. Not a native codec-only ratio or physical allocated space."});
            save_new(
                f.directory()
                    .join(format!("object-stats-{}.json", corpus::timestamp_ns())),
                &value,
            )?;
            println!("{value}");
        }
        _ => bail!("Expected init, contract, writer, watch, verify or stats"),
    }
    Ok(())
}
