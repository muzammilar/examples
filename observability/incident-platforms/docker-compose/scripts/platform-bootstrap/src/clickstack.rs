//! Native ClickStack metadata startup; never qualifies workload durability.
use crate::{
    invalid,
    workflow::{BACKENDS, Output, Runtime},
};
use serde_json::{Value, json};
use std::{io, time::Duration};

pub const ROLES: [(&str, u64, u64); 4] = [
    ("clickstack-clickhouse", 4_000_000_000, 7 * 1024_u64.pow(3)),
    ("clickstack-mongo", 1_000_000_000, 1024_u64.pow(3)),
    ("clickstack-app", 1_500_000_000, 2 * 1024_u64.pow(3)),
    ("clickstack-collector", 1_500_000_000, 2 * 1024_u64.pow(3)),
];
pub const REQUEST: &str = r#"
const [url,method,body,cookie,token]=process.argv.slice(1);
const headers={'Content-Type':'application/json'};
if(cookie)headers.Cookie=cookie;
if(token)headers.Authorization=token;
const response=await fetch(url,{method,headers,body:body==='null'?undefined:body,redirect:'manual',signal:AbortSignal.timeout(5000)});
const reader=response.body?.getReader(); const chunks=[]; let bytes=0;
if(reader)for(;;){const part=await reader.read();if(part.done)break;bytes+=part.value.byteLength;if(bytes>1048576){await reader.cancel();throw Error('Oversized native API response');}chunks.push(part.value);}
const text=new TextDecoder().decode(Buffer.concat(chunks));
console.log(JSON.stringify({status:response.status,body:text,cookies:response.headers.getSetCookie()}));
"#;

fn decoded(output: Output) -> io::Result<Value> {
    if output.exit != 0 {
        return Err(invalid(format!(
            "Native API request failed: {}",
            output.stderr
        )));
    }
    serde_json::from_str(&output.stdout).map_err(io::Error::other)
}
fn request(
    r: &mut impl Runtime,
    path: &str,
    body: Option<Value>,
    cookie: &str,
    token: &str,
) -> io::Result<Value> {
    let url = match path {
        "/ready" | "/installation" | "/register/password" | "/login/password" | "/team"
        | "/connections" | "/sources" => format!("http://127.0.0.1:8000{path}"),
        "/collector-health" => "http://clickstack-collector:13133/".into(),
        "/collector-logs" => "http://clickstack-collector:4318/v1/logs".into(),
        _ => return Err(invalid("Unknown native API path")),
    };
    let method = if body.is_some() { "POST" } else { "GET" };
    let body = body.unwrap_or(Value::Null).to_string();
    let value = decoded(r.probe(&[
        "exec",
        "--no-TTY",
        "clickstack-app",
        "node",
        "--input-type=module",
        "-e",
        REQUEST,
        &url,
        method,
        &body,
        cookie,
        token,
    ])?)?;
    if value["status"]
        .as_u64()
        .is_none_or(|status| !(100..=599).contains(&status))
        || !value["body"].is_string()
        || value["cookies"]
            .as_array()
            .is_none_or(|cookies| !cookies.iter().all(Value::is_string))
    {
        return Err(invalid("Malformed native API response"));
    }
    Ok(value)
}
fn clickhouse(r: &mut impl Runtime, query: &str, check: bool) -> io::Result<Output> {
    let args = [
        "exec",
        "--no-TTY",
        "clickstack-clickhouse",
        "clickhouse-client",
        "--user",
        "lab",
        "--password",
        "Local-clickstack-only",
        "--query",
        query,
    ];
    if check {
        r.compose(&args)
    } else {
        r.probe(&args)
    }
}
fn setup(r: &mut impl Runtime, started: &mut bool) -> io::Result<()> {
    r.exclusive()?;
    if r.actors()? {
        return Err(invalid("Live actors prevent switching native platforms"));
    }
    for role in BACKENDS {
        if !ROLES.iter().any(|entry| entry.0 == role)
            && !r
                .compose(&["ps", "--quiet", role])?
                .stdout
                .trim()
                .is_empty()
        {
            return Err(invalid(
                "Stop/reconcile the previous platform before switching",
            ));
        }
    }
    let manifest = r.manifest()?;
    r.save("source.json", &manifest)?;
    let config = decoded(r.compose(&["--profile", "clickstack", "config", "--format", "json"])?)?;
    r.volumes(&config)?;
    for (role, _, _) in ROLES {
        let image = config["services"][role]["image"]
            .as_str()
            .ok_or_else(|| invalid("Missing native image"))?;
        if !r.image_available(image)? {
            r.pull(role, image)?;
        }
    }
    let capacity = decoded(r.tool(&["--mode=filesystem"], true)?)?;
    r.save("filesystem.json", &capacity)?;
    if capacity["filesystem_available_bytes"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid native disk capacity"))?
        < 8 * 1024_u64.pow(3)
    {
        return Err(invalid(
            "Fewer than 8 GiB free after artifact download; do not start input",
        ));
    }
    let config = decoded(r.compose(&["--profile", "clickstack", "config", "--format", "json"])?)?;
    r.volumes(&config)?;
    r.save("configuration.json", &config)?;
    *started = true;
    r.compose(&[
        "up",
        "--detach",
        "--no-recreate",
        "--pull",
        "never",
        "clickstack-clickhouse",
        "clickstack-mongo",
        "clickstack-app",
        "clickstack-collector",
    ])?;
    let mut snapshots = serde_json::Map::new();
    for (role, cpu, memory) in ROLES {
        let row = r.owned(role)?;
        if row["HostConfig"]["NanoCpus"].as_u64() != Some(cpu)
            || row["HostConfig"]["Memory"].as_u64() != Some(memory)
        {
            return Err(invalid(format!(
                "Effective native role budget differs: {role}"
            )));
        }
        if row["Config"]["Image"] != config["services"][role]["image"] {
            return Err(invalid(format!("Existing native image differs: {role}")));
        }
        snapshots.insert(role.into(), json!({"id":row["Id"],"image":row["Image"],"reference":row["Config"]["Image"],"budget":[cpu,memory],"mounts":row["Mounts"]}));
    }
    r.save("effective-roles.json", &Value::Object(snapshots))?;
    let start = r.clock();
    loop {
        if r.clock().saturating_sub(start) >= Duration::from_secs(90) {
            return Err(invalid("Native ClickHouse did not become ready"));
        }
        let version = clickhouse(r, "SELECT version() FORMAT JSONEachRow", false)?;
        if version.exit == 0 {
            r.text("clickhouse-version.jsonl", &version.stdout)?;
            break;
        }
        if r.owned("clickstack-clickhouse")?["State"]["Running"] != true {
            return Err(invalid("Native ClickHouse exited during startup"));
        }
        r.pause();
    }
    let start = r.clock();
    loop {
        if r.clock().saturating_sub(start) >= Duration::from_secs(180) {
            return Err(invalid(
                "Native app readiness/MongoDB connection did not pass",
            ));
        }
        if let Ok(ready) = request(r, "/ready", None, "", "")
            && ready["status"] == 200
        {
            r.save("native-ready.json", &ready)?;
            break;
        }
        r.pause();
        r.pause();
    }
    let installation = request(r, "/installation", None, "", "")?;
    r.save("installation-before.json", &installation)?;
    if installation["status"] != 200 {
        return Err(invalid("Native installation API failed"));
    }
    let installation_body: Value =
        serde_json::from_str(installation["body"].as_str().unwrap()).map_err(io::Error::other)?;
    let exists = installation_body["isTeamExisting"]
        .as_bool()
        .ok_or_else(|| invalid("Malformed native installation state"))?;
    let mut credentials =
        json!({"email":"incident@example.test","password":"Local-Incident-P4ssword!"});
    if !exists {
        credentials["confirmPassword"] = credentials["password"].clone();
    }
    let auth = request(
        r,
        if exists {
            "/login/password"
        } else {
            "/register/password"
        },
        Some(credentials),
        "",
        "",
    )?;
    r.save("native-auth.json", &auth)?;
    if ![200, 302, 303]
        .iter()
        .any(|status| auth["status"] == *status)
        || auth["cookies"].as_array().unwrap().is_empty()
    {
        return Err(invalid(
            "Native registration/login did not establish a session",
        ));
    }
    let cookie = auth["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    for path in ["/team", "/connections", "/sources"] {
        let value = request(r, path, None, &cookie, "")?;
        r.save(&format!("{}.json", &path[1..]), &value)?;
        if value["status"] != 200 {
            return Err(invalid(format!("Native authenticated API failed: {path}")));
        }
    }
    let version = clickhouse(r, "SELECT version() FORMAT JSONEachRow", true)?;
    r.text("clickhouse-version.jsonl", &version.stdout)?;
    let mongo = r.compose(&[
        "exec",
        "--no-TTY",
        "clickstack-mongo",
        "mongosh",
        "--quiet",
        "--eval",
        "JSON.stringify({version:db.version(),ping:db.adminCommand({ping:1})})",
    ])?;
    r.text("mongo-version.json", &mongo.stdout)?;
    let start = r.clock();
    let mut last = String::new();
    loop {
        if r.clock().saturating_sub(start) >= Duration::from_secs(90) {
            return Err(invalid(format!("Native collector readiness: {last}")));
        }
        match request(r, "/collector-health", None, "", "") {
            Ok(health) => {
                r.save("collector-health.json", &health)?;
                if health["status"] == 200 {
                    break;
                }
                last = health["status"].to_string();
            }
            Err(error) => last = error.to_string(),
        }
        r.pause();
    }
    let unauthorized = request(r, "/collector-logs", Some(json!({})), "", "")?;
    let authorized = request(
        r,
        "/collector-logs",
        Some(json!({})),
        "",
        "local-incident-ingestion-token-only",
    )?;
    let admitted =
        [401, 403].iter().any(|s| unauthorized["status"] == *s) && authorized["status"] == 200;
    r.save("ingress-auth-probes.json", &json!({"unauthenticated":unauthorized,"authenticated_empty_otlp_json":authorized,"scope":"Empty requests only, no workload corpus or durability assertion"}))?;
    if !admitted {
        return Err(invalid(
            "Native ingestion authentication did not match its contract",
        ));
    }
    let tables = clickhouse(r, "SHOW TABLES FROM default FORMAT JSONEachRow", true)?;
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
                    .ok_or_else(|| invalid("Missing inspected log container ID"))?;
                let logs = r.logs(id)?;
                r.text(
                    &format!("{role}.log"),
                    &format!("{}\n{}", logs.stdout, logs.stderr),
                )?;
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = result {
            errors.push(format!("{role}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(invalid(errors.join("; ")))
    }
}
pub fn run(r: &mut impl Runtime) -> io::Result<()> {
    let mut started = false;
    let mut result = setup(r, &mut started);
    if started {
        if let Err(error) = diagnostics(r) {
            result = Err(invalid(match result {
                Ok(()) => error.to_string(),
                Err(primary) => format!("{primary}; diagnostics: {error}"),
            }));
        }
        let status = if result.is_ok() {
            json!({"native_metadata_bootstrap_passed":true,"workload_qualified":false,"scope":"Native app/readiness/Mongo CRUD/source defaults only; collector admission/schema and full corpus are separate gates"})
        } else {
            json!({"native_metadata_bootstrap_passed":false,"workload_qualified":false})
        };
        if let Err(error) = r.save("status.json", &status) {
            return Err(invalid(format!(
                "{}; status publication: {error}",
                result.err().map(|e| e.to_string()).unwrap_or_default()
            )));
        }
    }
    result
}
