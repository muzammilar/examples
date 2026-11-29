mod corpus;
mod storage;
mod workload;
use anyhow::{Context, Result, bail};
use corpus::Fixture;
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("source") => print!("{}", std::fs::read_to_string("/source.sha256")?),
        Some("init") => println!(
            "{}",
            Fixture::create(
                args.get(1).context("objects")?.parse()?,
                args.get(2).context("payload")?.parse()?
            )?
            .run
        ),
        Some(mode) => {
            let f = Fixture::load(args.get(1).context("run")?)?;
            match mode {
                "writer" => {
                    workload::writer(&f, args.get(2).context("interval ms")?.parse()?).await?
                }
                "watch" => workload::watch(&f).await?,
                "verify" => workload::verify(&f).await?,
                "multipart" => workload::multipart(&f).await?,
                _ => bail!("Unknown mode"),
            }
        }
        None => bail!("Expected source/init/writer/watch/verify/multipart"),
    };
    Ok(())
}
