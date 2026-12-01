//! SigNoz service/schema startup. Workload correctness stays independent.
use crate::{
    invalid,
    workflow::{BACKENDS, Output, Runtime},
};
use serde_json::{Value, json};
use std::{io, time::Duration};

pub const ROLES: [(&str, u64, u64); 5] = [
    ("signoz-clickhouse", 4_000_000_000, 7 * 1024_u64.pow(3)),
    ("signoz-keeper", 500_000_000, 512 * 1024_u64.pow(2)),
    ("signoz-postgres", 500_000_000, 512 * 1024_u64.pow(2)),
    ("signoz-app", 1_500_000_000, 2 * 1024_u64.pow(3)),
    ("signoz-collector", 1_500_000_000, 2 * 1024_u64.pow(3)),
];
pub const LOCAL_IMAGE: &str = "obs-incident-platforms-signoz-clickhouse:local";
fn decode(output: Output) -> io::Result<Value> {
    serde_json::from_str(&output.stdout).map_err(io::Error::other)
}
fn combined(output: &Output) -> String {
    format!("{}\n{}", output.stdout, output.stderr)
}
fn wait(r: &mut impl Runtime, description: &str, args: &[&str]) -> io::Result<Output> {
    let start = r.clock();
    let mut last = String::new();
    while r.clock().saturating_sub(start) < Duration::from_secs(120) {
        let output = r.probe(args)?;
        if output.exit == 0 {
            return Ok(output);
        }
        last = combined(&output);
        r.pause();
    }
    let tail = last
        .chars()
        .rev()
        .take(2000)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    Err(invalid(format!(
        "{description} did not become ready: {tail}"
    )))
}
fn setup(r: &mut impl Runtime, attempt: &str) -> io::Result<()> {
    r.exclusive()?;
    if r.actors()? {
        return Err(invalid("Live actors prevent changing platform"));
    }
    for role in BACKENDS {
        if !ROLES.iter().any(|entry| entry.0 == role)
            && !r
                .compose(&["ps", "--quiet", role])?
                .stdout
                .trim()
                .is_empty()
        {
            return Err(invalid(format!(
                "Stop/preserve the previous native platform first: {role}"
            )));
        }
    }
    let manifest = r.manifest()?;
    r.save("source.json", &manifest)?;
    let configuration =
        decode(r.compose(&["--profile", "signoz", "config", "--format", "json"])?)?;
    r.save("configuration.json", &configuration)?;
    r.volumes(&configuration)?;
    if configuration["services"]["signoz-clickhouse"]["image"] != LOCAL_IMAGE
        || configuration["services"]["signoz-migrator"]["image"]
            != configuration["services"]["signoz-collector"]["image"]
    {
        return Err(invalid("Unexpected SigNoz helper/migrator image"));
    }
    for (role, _, _) in ROLES {
        if role == "signoz-clickhouse" {
            continue;
        }
        let image = configuration["services"][role]["image"]
            .as_str()
            .ok_or_else(|| invalid("Missing native image"))?;
        if !r.image_available(image)? {
            r.pull(role, image)?
        }
    }
    let build = r.compose(&["build", "signoz-clickhouse"])?;
    r.text("helper-build.log", &combined(&build))?;
    let capacity = decode(r.tool(&["--mode=filesystem"], true)?)?;
    r.save("filesystem.json", &capacity)?;
    if capacity["filesystem_available_bytes"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid native disk capacity"))?
        < 8 * 1024_u64.pow(3)
    {
        return Err(invalid("Fewer than 8 GiB free; do not start native input"));
    }
    r.compose(&[
        "up",
        "--detach",
        "--no-recreate",
        "--pull",
        "never",
        "signoz-keeper",
        "signoz-clickhouse",
        "signoz-postgres",
    ])?;
    let version = wait(
        r,
        "Native ClickHouse",
        &[
            "exec",
            "--no-TTY",
            "signoz-clickhouse",
            "clickhouse-client",
            "--password",
            "Local-Signoz-only",
            "--query",
            "SELECT version() FORMAT JSONEachRow",
        ],
    )?;
    r.text("clickhouse-version.jsonl", &version.stdout)?;
    wait(
        r,
        "Native PostgreSQL",
        &[
            "exec",
            "--no-TTY",
            "signoz-postgres",
            "pg_isready",
            "--username",
            "signoz",
            "--dbname",
            "signoz",
        ],
    )?;
    let settings = r.compose(&[
        "exec",
        "--no-TTY",
        "signoz-postgres",
        "psql",
        "--username",
        "signoz",
        "--dbname",
        "signoz",
        "--tuples-only",
        "--command",
        "SHOW server_version; SHOW fsync; SHOW synchronous_commit;",
    ])?;
    r.text("postgres-settings.txt", &settings.stdout)?;
    let keeper = wait(
        r,
        "Native Keeper",
        &[
            "exec",
            "--no-TTY",
            "signoz-keeper",
            "clickhouse-keeper-client",
            "--host",
            "localhost",
            "--port",
            "9181",
            "--query",
            "ls",
        ],
    )?;
    r.text("keeper-ready.txt", &keeper.stdout)?;
    let name = format!("obs-incident-platforms-signoz-migrator-{attempt}");
    let migration = r.probe(&["run", "--no-deps", "--name", &name, "signoz-migrator"])?;
    r.text("migration.log", &combined(&migration))?;
    if migration.exit != 0 {
        return Err(invalid(
            "Native schema migration failed; retain all native state and migrator container",
        ));
    }
    r.compose(&[
        "up",
        "--detach",
        "--no-recreate",
        "--pull",
        "never",
        "signoz-app",
    ])?;
    let health = wait(
        r,
        "Native SigNoz app",
        &[
            "exec",
            "--no-TTY",
            "signoz-app",
            "wget",
            "--quiet",
            "--output-document=-",
            "http://localhost:8080/api/v1/health",
        ],
    )?;
    r.text("app-health.json", &health.stdout)?;
    r.compose(&[
        "up",
        "--detach",
        "--no-recreate",
        "--pull",
        "never",
        "signoz-collector",
    ])?;
    wait(
        r,
        "Native collector",
        &[
            "exec",
            "--no-TTY",
            "signoz-app",
            "wget",
            "--quiet",
            "--output-document=-",
            "http://signoz-collector:13133",
        ],
    )?;
    let mut effective = serde_json::Map::new();
    for (role, cpu, memory) in ROLES {
        let row = r.owned(role)?;
        if row["State"]["Running"] != true
            || row["State"]["Paused"] != false
            || row["HostConfig"]["NanoCpus"].as_u64() != Some(cpu)
            || row["HostConfig"]["Memory"].as_u64() != Some(memory)
            || row["Config"]["Image"] != configuration["services"][role]["image"]
        {
            return Err(invalid(format!(
                "Effective native budget/topology differs: {role}"
            )));
        }
        effective.insert(role.into(),json!({"id":row["Id"],"image":row["Image"],"reference":row["Config"]["Image"],"mounts":row["Mounts"],"budget":[cpu,memory]}));
    }
    r.save("effective-roles.json", &Value::Object(effective))?;
    let tables=r.compose(&["exec","--no-TTY","signoz-clickhouse","clickhouse-client","--password","Local-Signoz-only","--query","SELECT database,name,engine FROM system.tables WHERE database LIKE 'signoz_%' ORDER BY database,name FORMAT JSONEachRow"])?;
    r.text("native-tables.jsonl", &tables.stdout)
}
fn diagnostics(r: &mut impl Runtime) -> io::Result<()> {
    let mut errors = Vec::new();
    for (role, _, _) in ROLES {
        let result = (|| {
            if !r
                .compose(&["ps", "--all", "--quiet", role])?
                .stdout
                .trim()
                .is_empty()
            {
                let row = r.owned(role)?;
                r.save(&format!("{role}-state.json"), &row["State"])?;
                let id = row["Id"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing native diagnostic ID"))?;
                let logs = r.logs(id)?;
                r.text(&format!("{role}.log"), &combined(&logs))?;
            }
            Ok::<(), io::Error>(())
        })();
        if let Err(error) = result {
            errors.push(format!("{role}: {error}"))
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(invalid(errors.join("; ")))
    }
}
pub fn run(r: &mut impl Runtime, attempt: &str) -> io::Result<()> {
    if attempt.len() != 32
        || !attempt
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("Invalid native attempt ID"));
    }
    let result = setup(r, attempt);
    let cleanup = diagnostics(r);
    let result = match (result, cleanup) {
        (Err(primary), Err(cleanup)) => Err(invalid(format!("{primary}; diagnostics: {cleanup}"))),
        (Err(primary), _) => Err(primary),
        (Ok(()), cleanup) => cleanup,
    };
    let status = if result.is_ok() {
        json!({"native_bootstrap_passed":true,"workload_qualified":false,"scope":"Native migration/services only; no corpus, independent value oracle or crash qualification yet"})
    } else {
        json!({"native_bootstrap_passed":false,"workload_qualified":false})
    };
    if let Err(saved) = r.save("status.json", &status) {
        return Err(invalid(format!(
            "{}; status publication: {saved}",
            result.err().map(|e| e.to_string()).unwrap_or_default()
        )));
    }
    result
}
