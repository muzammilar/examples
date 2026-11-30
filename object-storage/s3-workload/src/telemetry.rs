use crate::{Result, load, require, save};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

/// No proxy variables, redirects, credentials, metadata lookup or public routes.
pub struct LocalHttp(reqwest::blocking::Client);
impl LocalHttp {
    pub fn new() -> Result<Self> {
        Self::with_timeout(15)
    }
    pub fn with_timeout(seconds: u64) -> Result<Self> {
        Ok(Self(
            reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(seconds))
                .build()?,
        ))
    }
    pub fn get(&self, url: &str) -> Result<Vec<u8>> {
        let parsed = reqwest::Url::parse(url)?;
        let owned = parsed.scheme() == "http"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.fragment().is_none()
            && match (parsed.host_str(), parsed.port_or_known_default()) {
                (Some("s3"), Some(8405)) => {
                    parsed.path() == "/stats;csv" && parsed.query().is_none()
                }
                (Some(host), Some(8080)) => {
                    host.strip_prefix("volume").is_some_and(|n| {
                        n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "9"
                    }) && (parsed.path() == "/status" && parsed.query() == Some("pretty=y")
                        || !parsed.path()[1..].contains('/')
                            && parsed.query() == Some("proxied=true"))
                }
                (Some("filer0"), Some(8888)) => {
                    parsed.path().starts_with("/buckets/lab-objects/")
                        && parsed.query() == Some("metadata=true")
                }
                _ => false,
            };
        require(owned, "refusing unexpected local audit endpoint")?;
        let mut response = self.0.get(parsed).send()?.error_for_status()?;
        require(
            !response.status().is_redirection(),
            "audit redirect refused",
        )?;
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        require(
            bytes.len() <= 16 * 1024 * 1024,
            "audit response exceeds 16 MiB",
        )?;
        Ok(bytes)
    }
}

/// HAProxy's native stats format has unquoted fields for these counters.
/// Reject quotes instead of silently interpreting a more general CSV dialect.
pub fn proxy_report(csv: &str, backend: &str, expected: &[String]) -> Result<Value> {
    require(!expected.is_empty(), "expected proxy gateways are required")?;
    require(!csv.contains('"'), "quoted HAProxy CSV is unsupported")?;
    let mut lines = csv.lines();
    let header = lines
        .next()
        .ok_or("empty proxy CSV")?
        .trim_start_matches(['#', ' '])
        .split(',')
        .collect::<Vec<_>>();
    let mut servers = serde_json::Map::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let fields = line.split(',').collect::<Vec<_>>();
        require(fields.len() == header.len(), "malformed proxy CSV row")?;
        let row = header
            .iter()
            .zip(fields.iter())
            .map(|(k, v)| (*k, *v))
            .collect::<BTreeMap<_, _>>();
        let value = |name: &str| -> Result<&str> {
            row.get(name)
                .copied()
                .ok_or_else(|| format!("missing proxy CSV field: {name}").into())
        };
        let name = value("svname")?;
        if value("pxname")? != backend || !expected.iter().any(|s| s == name) {
            continue;
        }
        require(
            value("status")? == "UP" && value("lbtot")?.parse::<u64>()? > 0,
            format!("gateway is not routed/used: {name}"),
        )?;
        require(
            !servers.contains_key(name),
            "duplicate expected proxy backend",
        )?;
        let mut counters = serde_json::Map::new();
        for key in [
            "status",
            "check_status",
            "lbtot",
            "bin",
            "bout",
            "econ",
            "eresp",
        ] {
            counters.insert(key.to_owned(), json!(value(key)?));
        }
        servers.insert(name.to_owned(), Value::Object(counters));
    }
    require(
        servers.len() == expected.iter().collect::<BTreeSet<_>>().len(),
        "missing expected proxy backends",
    )?;
    Ok(Value::Object(servers))
}

pub fn seaweed_placement(statuses: &[Value]) -> Result<BTreeMap<String, Vec<Value>>> {
    require(statuses.len() == 9, "nine volume status responses required")?;
    let mut replicas = BTreeMap::<String, Vec<Value>>::new();
    for (node, status) in statuses.iter().enumerate() {
        if status.get("Volumes").is_none_or(Value::is_null) {
            continue;
        }
        for volume in status["Volumes"]
            .as_array()
            .ok_or("Volumes must be an array")?
        {
            let id = volume["Id"]
                .as_u64()
                .ok_or("invalid native volume ID")?
                .to_string();
            require(
                volume["FileCount"].is_u64() && volume["Size"].is_u64(),
                "invalid native volume counters",
            )?;
            let copies = replicas.entry(id).or_default();
            require(
                !copies.iter().any(|v| v["node"] == node),
                "duplicate native volume on one node",
            )?;
            copies.push(json!({"node": node, "zone": node / 3, "files": volume["FileCount"], "bytes": volume["Size"]}));
        }
    }
    require(!replicas.is_empty(), "no native volumes found")?;
    Ok(replicas)
}
pub fn seaweed_audit(root: &Path, snapshot: bool) -> Result<Value> {
    let http = LocalHttp::new()?;
    let start = Instant::now();
    loop {
        let statuses = (0..9)
            .map(|n| {
                Ok(serde_json::from_slice(
                    &http.get(&format!("http://volume{n}:8080/status?pretty=y"))?,
                )?)
            })
            .collect::<Result<Vec<Value>>>()?;
        let replicas = seaweed_placement(&statuses)?;
        if snapshot {
            let keys = replicas.keys().collect::<Vec<_>>();
            save(root, "physical-baseline", &keys)?;
            return Ok(json!({"snapshot_volumes": replicas.len()}));
        }
        let expected: Vec<String> =
            load(root, "physical-baseline")?.ok_or("missing physical baseline")?;
        let incomplete = expected
            .iter()
            .filter(|id| {
                replicas.get(*id).map(|rs| {
                    rs.iter()
                        .filter_map(|r| r["zone"].as_u64())
                        .collect::<BTreeSet<_>>()
                        .len()
                }) != Some(3)
            })
            .collect::<Vec<_>>();
        if incomplete.is_empty() {
            let report = json!({"logical_volumes": replicas.len(), "replicas": replicas.values().map(|v| v.len()).sum::<usize>(), "missing_zone_replicas": 0, "wait_seconds": start.elapsed().as_secs_f64()});
            save(root, "physical-recovery", &report)?;
            save(root, "volume-placement", &replicas)?;
            return Ok(report);
        }
        require(
            start.elapsed() <= Duration::from_secs(600),
            format!("volume repair timeout: {incomplete:?}"),
        )?;
        std::thread::sleep(Duration::from_secs(10));
    }
}
