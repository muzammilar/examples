//! Whole Grafana startup, separate from data/source qualification.
use crate::invalid;
use serde_json::{Value, json};
use std::{io, time::Duration};
pub const ROLES: [(&str, u64, u64); 5] = [
    ("prometheus", 2_000_000_000, 3 * 1024_u64.pow(3)),
    ("loki", 2_000_000_000, 4 * 1024_u64.pow(3)),
    ("tempo", 2_000_000_000, 3 * 1024_u64.pow(3)),
    ("grafana", 1_500_000_000, 1536 * 1024_u64.pow(2)),
    ("grafana-collector", 500_000_000, 512 * 1024_u64.pow(2)),
];
pub const BACKENDS: [&str; 16] = [
    "prometheus",
    "loki",
    "tempo",
    "grafana",
    "grafana-collector",
    "openobserve",
    "openobserve-sync",
    "clickstack-clickhouse",
    "clickstack-mongo",
    "clickstack-app",
    "clickstack-collector",
    "signoz-clickhouse",
    "signoz-keeper",
    "signoz-postgres",
    "signoz-app",
    "signoz-collector",
];
pub struct Output {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}
impl Output {
    pub fn log(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}
pub trait Runtime {
    fn exclusive(&mut self) -> io::Result<()>;
    fn volumes(&mut self, config: &Value) -> io::Result<()>;
    fn actors(&mut self) -> io::Result<bool>;
    fn compose(&mut self, args: &[&str]) -> io::Result<Output>;
    fn probe(&mut self, args: &[&str]) -> io::Result<Output> {
        self.compose(args)
    }
    fn logs(&mut self, _id: &str) -> io::Result<Output> {
        Err(invalid("Native runtime does not support container logs"))
    }
    fn tool(&mut self, args: &[&str], check: bool) -> io::Result<Output>;
    fn owned(&mut self, role: &str) -> io::Result<Value>;
    fn image_available(&mut self, image: &str) -> io::Result<bool>;
    fn pull(&mut self, role: &str, image: &str) -> io::Result<()>;
    fn manifest(&mut self) -> io::Result<Value>;
    fn save(&mut self, name: &str, value: &Value) -> io::Result<()>;
    fn text(&mut self, name: &str, value: &str) -> io::Result<()>;
    fn clock(&self) -> Duration;
    fn pause(&mut self);
}
fn value(output: Output) -> io::Result<Value> {
    serde_json::from_str(&output.stdout).map_err(|e| invalid(e.to_string()))
}
fn configuration(r: &mut impl Runtime) -> io::Result<Value> {
    value(r.compose(&["--profile", "grafana", "config", "--format", "json"])?)
}
pub fn active(r: &mut impl Runtime) -> io::Result<()> {
    r.exclusive()?;
    let config = configuration(r)?;
    for role in BACKENDS {
        if !ROLES.iter().any(|v| v.0 == role)
            && !r
                .compose(&["ps", "--quiet", role])?
                .stdout
                .trim()
                .is_empty()
        {
            return Err(invalid(format!("A competing platform is active: {role}")));
        }
    }
    for (role, cpu, memory) in ROLES {
        let row = r.owned(role)?;
        let expected = config["services"][role]["image"]
            .as_str()
            .filter(|image| !image.is_empty())
            .ok_or_else(|| invalid("Missing pinned Grafana image"))?;
        if row["Config"]["Image"].as_str() != Some(expected)
            || row["State"]["Running"] != true
            || row["State"]["Paused"] != false
            || row["HostConfig"]["NanoCpus"].as_u64() != Some(cpu)
            || row["HostConfig"]["Memory"].as_u64() != Some(memory)
        {
            return Err(invalid(format!(
                "Effective native role/budget differs: {role}"
            )));
        }
    }
    Ok(())
}
pub fn bootstrap(r: &mut impl Runtime) -> io::Result<()> {
    r.exclusive()?;
    if r.actors()? {
        return Err(invalid("Live actors prevent setup"));
    }
    for role in BACKENDS {
        if !ROLES.iter().any(|v| v.0 == role)
            && !r
                .compose(&["ps", "--quiet", role])?
                .stdout
                .trim()
                .is_empty()
        {
            return Err(invalid(format!(
                "Stop/preserve previous platform first: {role}"
            )));
        }
    }
    let config = configuration(r)?;
    r.volumes(&config)?;
    let manifest = r.manifest()?;
    r.save("source.json", &manifest)?;
    r.save("configuration.json", &config)?;
    for (role, _, _) in ROLES {
        let image = config["services"][role]["image"]
            .as_str()
            .ok_or_else(|| invalid("Missing pinned Grafana image"))?;
        if !r.image_available(image)? {
            r.pull(role, image)?;
        }
    }
    let capacity = value(r.tool(&["--mode=filesystem"], true)?)?;
    r.save("filesystem.json", &capacity)?;
    if capacity["filesystem_available_bytes"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid native disk capacity"))?
        < 8 * 1024_u64.pow(3)
    {
        return Err(invalid(
            "Fewer than 8 GiB free after artifact download; no input",
        ));
    }
    for role in [
        "grafana-prometheus-init",
        "grafana-loki-init",
        "grafana-tempo-init",
        "grafana-app-init",
    ] {
        let response = r.compose(&["run", "--rm", "--no-deps", role])?;
        r.text(&format!("{role}.log"), &response.log())?;
    }
    r.compose(&[
        "up",
        "--detach",
        "--no-recreate",
        "--pull",
        "never",
        "prometheus",
        "loki",
        "tempo",
        "grafana",
        "grafana-collector",
    ])?;
    active(r)?;
    let mut effective = serde_json::Map::new();
    for (role, _, _) in ROLES {
        let row = r.owned(role)?;
        let mut selected = serde_json::Map::new();
        for key in ["Id", "Image", "Mounts", "HostConfig"] {
            selected.insert(
                key.into(),
                row.get(key)
                    .ok_or_else(|| invalid("Incomplete native role inspection"))?
                    .clone(),
            );
        }
        effective.insert(role.into(), Value::Object(selected));
    }
    r.save("effective-roles.json", &Value::Object(effective))?;
    let start = r.clock();
    while r.clock().saturating_sub(start) < Duration::from_secs(180) {
        let result = r.tool(&["--mode=health", "--backend=grafana"], false)?;
        r.text("health.log", &result.log())?;
        if result.exit == 0 {
            return r.save(
                "status.json",
                &json!({"native_roles_ready":true,"source_qualified":false}),
            );
        }
        r.pause();
    }
    Err(invalid(
        "Whole native Grafana profile not ready; preserve setup logs",
    ))
}

pub fn replay(request: &Value) -> io::Result<Value> {
    struct Saved<'a> {
        request: &'a Value,
        index: usize,
        files: serde_json::Map<String, Value>,
        tick: std::cell::Cell<u64>,
    }
    impl Saved<'_> {
        fn event(&mut self, operation: &str, args: &[&str]) -> io::Result<Value> {
            let value = &self.request["events"][self.index];
            if value.is_null() {
                return Err(invalid(
                    if operation == "compose" && args.first() == Some(&"run") {
                        format!(
                            "Unavailable archived response: {}.log",
                            args.last().unwrap()
                        )
                    } else {
                        "Unavailable archived role inspection".into()
                    },
                ));
            }
            if value["operation"] != operation || (!args.is_empty() && value["args"] != json!(args))
            {
                return Err(invalid("Replay command sequence differs"));
            }
            self.index += 1;
            Ok(value.clone())
        }
        fn output(&mut self, operation: &str, args: &[&str]) -> io::Result<Output> {
            let v = self.event(operation, args)?;
            Ok(Output {
                exit: v["exit"]
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| invalid("Invalid replay exit"))?,
                stdout: v["stdout"].as_str().unwrap_or("").into(),
                stderr: v["stderr"].as_str().unwrap_or("").into(),
            })
        }
    }
    impl Runtime for Saved<'_> {
        fn exclusive(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn actors(&mut self) -> io::Result<bool> {
            if self.request["platform"] == "clickstack" || self.request["platform"] == "signoz" {
                let output = self.output(
                    "compose",
                    &[
                        "ps",
                        "--quiet",
                        "incident-workload",
                        "incident-publisher",
                        "incident-reader",
                    ],
                )?;
                if output.exit != 0 {
                    return Err(invalid(output.log()));
                }
                return Ok(!output.stdout.trim().is_empty());
            }
            Ok(false)
        }
        fn volumes(&mut self, _: &Value) -> io::Result<()> {
            Ok(())
        }
        fn compose(&mut self, args: &[&str]) -> io::Result<Output> {
            let output = self.output("compose", args)?;
            if output.exit != 0 {
                return Err(invalid(output.log()));
            }
            Ok(output)
        }
        fn probe(&mut self, args: &[&str]) -> io::Result<Output> {
            self.output("probe", args)
        }
        fn logs(&mut self, id: &str) -> io::Result<Output> {
            self.output("logs", &[id])
        }
        fn tool(&mut self, args: &[&str], check: bool) -> io::Result<Output> {
            let output = self.output("tool", args)?;
            if check && output.exit != 0 {
                return Err(invalid(output.log()));
            }
            Ok(output)
        }
        fn owned(&mut self, role: &str) -> io::Result<Value> {
            let v = self.event("owned", &[])?;
            if v["role"] != role {
                return Err(invalid("Replay role differs"));
            }
            Ok(v["value"].clone())
        }
        fn image_available(&mut self, image: &str) -> io::Result<bool> {
            let v = self.event("image-inspect", &[])?;
            if v["image"] != image {
                return Err(invalid("Replay image differs"));
            }
            Ok(v["exit"] == 0)
        }
        fn pull(&mut self, role: &str, image: &str) -> io::Result<()> {
            let v = self.event("pull", &[])?;
            if v["image"] != image {
                return Err(invalid("Replay pull differs"));
            }
            self.text(
                &format!("{role}-pull.log"),
                &format!(
                    "{}{}",
                    v["stdout"].as_str().unwrap_or(""),
                    v["stderr"].as_str().unwrap_or("")
                ),
            )?;
            if v["exit"]
                .as_i64()
                .ok_or_else(|| invalid("Invalid replay pull exit"))?
                != 0
            {
                return Err(invalid("Anonymous pinned image pull failed"));
            }
            Ok(())
        }
        fn manifest(&mut self) -> io::Result<Value> {
            Ok(self.request["manifest"].clone())
        }
        fn save(&mut self, name: &str, value: &Value) -> io::Result<()> {
            self.files.insert(name.into(), value.clone());
            Ok(())
        }
        fn text(&mut self, name: &str, value: &str) -> io::Result<()> {
            self.save(name, &json!(value))
        }
        fn clock(&self) -> Duration {
            let tick = self.tick.get();
            self.tick.set(tick + 60);
            Duration::from_secs(tick)
        }
        fn pause(&mut self) {}
    }
    let mut saved = Saved {
        request,
        index: 0,
        files: Default::default(),
        tick: Default::default(),
    };
    let outcome = match if request["platform"] == "clickstack" {
        crate::clickstack::run(&mut saved)
    } else if request["platform"] == "signoz" {
        crate::signoz::run(&mut saved, request["attempt"].as_str().unwrap_or(""))
    } else {
        bootstrap(&mut saved)
    } {
        Ok(()) => json!({"passed":true}),
        Err(e) => {
            json!({"passed":false,"error":e.to_string(),"type":if e.to_string().starts_with("Whole native Grafana"){"TimeoutError"}else{"RuntimeError"}})
        }
    };
    Ok(json!({"produced":saved.files,"outcome":outcome,"events_consumed":saved.index}))
}
