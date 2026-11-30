use std::{
    env,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::Path,
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (path, prefix) = match args.as_slice() {
        [path] => (Path::new(path), None),
        [path, prefix] => (Path::new(path), Some(prefix.as_str())),
        _ => {
            return Err(io::Error::other(
                "usage: docker-resource-reducer WINDOW [PHASE_PREFIX]",
            ));
        }
    };
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular resource journal",
        ));
    }
    let report = docker_resource_reducer::reduce(path, BufReader::new(File::open(path)?), prefix)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report).map_err(io::Error::other)?;
    writeln!(stdout)
}
