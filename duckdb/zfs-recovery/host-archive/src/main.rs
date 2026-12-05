mod prelaunch;
mod process;
mod workflow;
use serde::Deserialize;
use std::{
    io::{self, Read},
    path::PathBuf,
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    archive_runtime: String,
    boot_profile: String,
    launch_name: String,
    python: String,
    host_binary_sha256: String,
    adapter_sha256: String,
    audit_binary_sha256: String,
    audit_source_sha256: String,
    audit_sources: Vec<(String, String)>,
}
impl Request {
    fn current(root: &std::path::Path) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        let base = root
            .join("docker-compose.yml")
            .to_string_lossy()
            .into_owned();
        let pair = format!(
            "{base}:{}",
            root.join("deploy/compose.python.yml").display()
        );
        let boot_profile = match std::env::var("COMPOSE_FILE").unwrap_or_default() {
            v if v.is_empty() || v == base => "native",
            v if v == pair => "legacy",
            _ => return Err(workflow::invalid("Unowned Compose profile")),
        };
        let mut sources = Vec::new();
        let mut material = String::new();
        for &name in workflow::AUDIT_FILES {
            let hash = workflow::digest(&root.join("recovery-audit").join(name))?;
            material += &format!("{name}:{hash}\n");
            sources.push((name.to_owned(), hash));
        }
        Ok(Self {
            archive_runtime: "python".into(),
            boot_profile: boot_profile.into(),
            launch_name: format!("duckdb-zfs-recovery-archive-{}", workflow::unique_id()?),
            python: std::env::var("PYTHON").unwrap_or_else(|_| "python3".into()),
            host_binary_sha256: workflow::digest(&std::env::current_exe()?)?,
            adapter_sha256: workflow::digest(&root.join("scripts/production.py"))?,
            audit_binary_sha256: workflow::digest(
                &root.join(".build/recovery-audit/ducklab-history"),
            )?,
            audit_source_sha256: format!("{:x}", Sha256::digest(material)),
            audit_sources: sources,
        })
    }
}
fn main() {
    let result = (|| -> io::Result<()> {
        let args: Vec<_> = std::env::args_os().collect();
        if args.len() == 2 && args[1] == "--source-sha256" {
            println!("{}", env!("HOST_ARCHIVE_SOURCE_SHA256"));
            return Ok(());
        }
        if args.len() == 4
            && [
                "--prepare-prelaunch",
                "--finalize-prelaunch",
                "--validate-prelaunch",
            ]
            .iter()
            .any(|v| args[1] == *v)
        {
            process::install_signals()?;
            let root = PathBuf::from(&args[2]);
            let request = Request::current(&root)?;
            let result = workflow::manage_prelaunch(
                &root,
                args[1]
                    .to_str()
                    .ok_or_else(|| workflow::invalid("Invalid management action"))?,
                args[3]
                    .to_str()
                    .ok_or_else(|| workflow::invalid("Invalid management reference"))?,
                request,
            )?;
            println!("{}", serde_json::to_string(&result)?);
            return Ok(());
        }
        if args.len() != 4 || (args[1] != "--run" && args[1] != "--replay-host") {
            return Err(workflow::invalid(
                "usage: ducklab-host-archive --run ROOT FRESH_CASE < REQUEST.json",
            ));
        }
        if args[1] == "--replay-host" {
            let root = PathBuf::from(&args[2]);
            let case = PathBuf::from(&args[3]);
            println!("{}", workflow::replay_host(&root, &case)?);
            return Ok(());
        }
        process::install_signals()?;
        let mut bytes = Vec::new();
        io::stdin().take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 || bytes.contains(&0) {
            return Err(workflow::invalid("Invalid host archive request"));
        }
        let root = PathBuf::from(&args[2]);
        let case = PathBuf::from(&args[3]);
        let request: Request = match serde_json::from_slice(&bytes) {
            Ok(request) => request,
            Err(error) => {
                let error = workflow::invalid(error);
                workflow::preparation_error(&root, &case, &error);
                return Err(error);
            }
        };
        let mut lease = workflow::SessionLease::new(&root, &case, &request)?;
        let mut session = match workflow::Session::new(root.clone(), case.clone(), request) {
            Ok(session) => session,
            Err(error) => {
                workflow::preparation_error(&root, &case, &error);
                return Err(error);
            }
        };
        lease.run(&mut session)?;
        println!("{}", PathBuf::from(&args[3]).display());
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("ducklab-host-archive: {error}");
        std::process::exit(if process::interrupted() { 130 } else { 1 })
    }
}
