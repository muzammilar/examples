mod docker;

use chrono::{DateTime, SecondsFormat, Utc};
use docker::Docker;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
    time::SystemTime,
};

const PROJECT: &str = "greptime-kind-support";
const SERVICE: &str = "wal0";
const BROKER: &str = "greptime-kind-support-wal0-1";
const RECEIPT: &str = "wal-bootstrap-check.json";
const NO_OP: &str = "0 key= value-bytes=0";
const UNSAFE: &str = "unsafe WAL initialization; refusing ingestion; inspect wal-bootstrap-check.json and metasrv logs; do not reset populated data";

fn topics() -> impl Iterator<Item = String> {
    (0..12).map(|index| format!("kind_telemetry_wal_{index}"))
}

fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> io::Result<T> {
    serde_json::from_str(raw).map_err(io::Error::other)
}

fn broker(docker: &Docker) -> io::Result<String> {
    let raw = docker.run(&["inspect", "--type", "container", BROKER])?;
    let [container]: [Value; 1] = parse(&raw)?;
    let labels = &container["Config"]["Labels"];
    let id = container["Id"].as_str().filter(|id| {
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    });
    if labels["com.docker.compose.project"] != PROJECT
        || labels["com.docker.compose.service"] != SERVICE
        || container["State"]["Running"] != true
    {
        return Err(io::Error::other("refusing foreign or stopped WAL broker"));
    }
    id.map(str::to_owned)
        .ok_or_else(|| io::Error::other("WAL broker has no immutable container ID"))
}

fn rpk(docker: &Docker, broker: &str, args: &[&str]) -> io::Result<String> {
    let mut command = vec!["exec", broker, "rpk"];
    command.extend_from_slice(args);
    docker.run(&command)
}

fn prepare(docker: &Docker, broker: &str) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Topic {
        name: String,
    }
    let list = rpk(docker, broker, &["topic", "list", "--format=json"])?;
    let existing: Vec<Topic> = parse(&list)?;
    let missing: Vec<_> = topics()
        .filter(|topic| !existing.iter().any(|entry| &entry.name == topic))
        .collect();
    if !missing.is_empty() {
        let mut create = vec!["topic", "create"];
        create.extend(missing.iter().map(String::as_str));
        create.extend(["--replicas", "3", "--partitions", "1"]);
        println!("{}", rpk(docker, broker, &create)?);
    }
    println!(
        "{}",
        rpk(
            docker,
            broker,
            &["cluster", "health", "--exit-when-healthy"]
        )?
    );
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    at: String,
    offset_zero: BTreeMap<String, String>,
    safe: bool,
}

fn noops(records: &BTreeMap<String, String>) -> bool {
    records.len() == 12 && topics().all(|topic| records.get(&topic).is_some_and(|row| row == NO_OP))
}

fn persist(directory: &Path, receipt: &Receipt, now: DateTime<Utc>) -> io::Result<()> {
    if !fs::symlink_metadata(directory)?.is_dir() {
        return Err(io::Error::other("WAL results must be a local directory"));
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut file, receipt).map_err(io::Error::other)?;
    writeln!(file)?;
    file.as_file().sync_all()?;
    let path = directory.join(RECEIPT);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            let archive = directory.join(format!(
                "wal-bootstrap-check-before-{}.json",
                now.format("%Y%m%dT%H%M%S%.6f")
            ));
            fs::hard_link(&path, archive)?;
        }
        Ok(_) => return Err(io::Error::other("WAL receipt must be a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    file.persist(path).map_err(io::Error::other)?;
    File::open(directory)?.sync_all()
}

fn check(docker: &Docker, broker: &str) -> io::Result<()> {
    let offset_zero = topics()
        .map(|topic| {
            let row = rpk(
                docker,
                broker,
                &[
                    "topic",
                    "consume",
                    &topic,
                    "--offset",
                    "0",
                    "--num",
                    "1",
                    "--format",
                    "%o key=%k value-bytes=%V\n",
                ],
            )?;
            Ok((topic, row.trim().to_owned()))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let receipt = Receipt {
        at: now.to_rfc3339_opts(SecondsFormat::Micros, false),
        safe: noops(&offset_zero),
        offset_zero,
    };
    persist(Path::new("results"), &receipt, now)?;
    if !receipt.safe {
        return Err(io::Error::other(UNSAFE));
    }
    println!("All 12 WAL topics reserve offset zero with a no-op");
    Ok(())
}

fn replay(path: &Path) -> io::Result<()> {
    const REPLAY_LIMIT: u64 = 1024 * 1024;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("Expected a regular WAL receipt file"));
    }
    let mut text = String::new();
    File::open(path)?
        .take(REPLAY_LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > REPLAY_LIMIT {
        return Err(io::Error::other("WAL receipt exceeds 1 MiB"));
    }
    let receipt: Receipt = parse(&text)?;
    DateTime::parse_from_rfc3339(&receipt.at).map_err(io::Error::other)?;
    if receipt.safe != noops(&receipt.offset_zero) {
        return Err(io::Error::other(
            "Recorded WAL verdict contradicts its offset-zero records",
        ));
    }
    serde_json::to_writer_pretty(io::stdout().lock(), &receipt).map_err(io::Error::other)?;
    writeln!(io::stdout().lock())?;
    if !receipt.safe {
        return Err(io::Error::other(UNSAFE));
    }
    Ok(())
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, path] if mode == "replay" => replay(Path::new(path)),
        [mode] if mode == "prepare" || mode == "check" => {
            let docker = Docker::local()?;
            let broker = broker(&docker)?;
            if mode == "prepare" {
                prepare(&docker, &broker)
            } else {
                check(&docker, &broker)
            }
        }
        _ => Err(io::Error::other(
            "usage: greptime-wal-bootstrap prepare | check | replay RECEIPT",
        )),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("greptime-wal-bootstrap: {error}");
            ExitCode::FAILURE
        }
    }
}
