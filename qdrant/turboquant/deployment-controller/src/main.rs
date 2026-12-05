mod actors;
mod oracles;
#[cfg(test)]
mod projected;
mod records;
mod storage;
mod transport;
mod workflow;
include!(concat!(env!("OUT_DIR"), "/supervision.rs"));
type NativeResult<T> = Result<T, Box<dyn std::error::Error>>;

fn run() -> NativeResult<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments == ["--source-sha256"] {
        println!("{}", env!("QDRANT_CONTROLLER_SOURCE"));
        return Ok(());
    }
    if arguments.len() != 2
        || !["process", "write-leader", "disk", "recover"].contains(&arguments[0].as_str())
    {
        return Err("usage: qdrant-deployment-controller MODE EXAMPLE_ROOT".into());
    }
    workflow::run(std::path::Path::new(&arguments[1]), &arguments[0])
}

fn main() {
    if let Err(error) = run() {
        eprintln!("qdrant controller: {error}");
        std::process::exit(1);
    }
}
