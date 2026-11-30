//! SigNoz migration ordering and empty OTLP Service probes, separate from ACK qualification.
use crate::{
    bootstrap_command::{Output, Platform, Session, Transport},
    invalid,
};
use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};
const SCOPE: &str = "Native telemetry/app migration and empty Service probes; retained ACK/source admission verdicts are separate";
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).to_owned()).collect()
}
trait Native {
    fn command(&mut self, args: &[String], timeout: Duration) -> io::Result<Output>;
    fn upgrade(&mut self) -> io::Result<Output>;
    fn text(&mut self, name: &str, value: &str) -> io::Result<()>;
    fn clock(&self) -> Duration;
    fn pause(&mut self);
}
fn checked(t: &mut impl Native, args: &[String], timeout: Duration) -> io::Result<Output> {
    let output = t.command(args, timeout)?;
    if output.exit != 0 {
        return Err(invalid(
            "Native bootstrap Kubernetes command failed; inspect retained logs",
        ));
    }
    Ok(output)
}
fn bootstrap(t: &mut impl Native) -> io::Result<()> {
    let migration = t.command(
        &args(&[
            "wait",
            "--for=condition=complete",
            "job/signoz-telemetrystore-migrator",
            "--timeout=300s",
        ]),
        Duration::from_secs(310),
    )?;
    t.text("telemetry-migration.log", &migration.log())?;
    if migration.exit != 0 {
        return Err(invalid(
            "Native telemetry migration did not complete; app remains fenced on fresh setup",
        ));
    }
    let state = checked(
        t,
        &args(&["get", "statefulset/signoz", "--output=json"]),
        Duration::from_secs(20),
    )?;
    let current: Value = serde_json::from_str(&state.stdout).map_err(|e| invalid(e.to_string()))?;
    let replicas = current["spec"]["replicas"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid native app replica count"))?;
    if replicas == 0 {
        let result = t.upgrade()?;
        t.text("app-start.log", &result.log())?;
        if result.exit != 0 {
            return Err(invalid(
                "Native app startup failed; preserved bootstrap log",
            ));
        }
    }
    for target in ["statefulset/signoz", "deployment/signoz-collector"] {
        checked(
            t,
            &args(&["rollout", "status", target, "--timeout=300s"]),
            Duration::from_secs(310),
        )?;
    }
    let start = t.clock();
    let mut attempts = Vec::new();
    while t.clock().saturating_sub(start) < Duration::from_secs(60) {
        let mut probes = Vec::new();
        for signal in ["metrics", "logs", "traces"] {
            let endpoint = format!("http://signoz-collector:4318/v1/{signal}");
            let output = t.command(
                &args(&[
                    "exec",
                    "signoz-0",
                    "--container",
                    "signoz",
                    "--",
                    "wget",
                    "-T",
                    "5",
                    "-q",
                    "-O",
                    "-",
                    "--header=Content-Type: application/json",
                    "--post-data={}",
                    &endpoint,
                ]),
                Duration::from_secs(20),
            )?;
            probes.push(json!({"signal":signal,"exit":output.exit,"stdout":output.stdout,"stderr":output.stderr}));
        }
        let passed = probes.iter().all(|p| p["exit"] == 0);
        attempts.push(probes);
        let mut saved = serde_json::to_string_pretty(&attempts).map_err(io::Error::other)?;
        saved.push('\n');
        t.text("empty-otlp-probes.json", &saved)?;
        if passed {
            return Ok(());
        }
        t.pause();
    }
    Err(invalid(
        "Native ingress was not reachable through its Service before source input",
    ))
}
impl Native for Session {
    fn command(&mut self, args: &[String], timeout: Duration) -> io::Result<Output> {
        self.raw_kube(args, timeout)
    }
    fn upgrade(&mut self) -> io::Result<Output> {
        self.upgrade_signoz()
    }
    fn text(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.save_text(name, value)
    }
    fn clock(&self) -> Duration {
        self.elapsed()
    }
    fn pause(&mut self) {
        Transport::pause(self)
    }
}
pub fn run(root: &Path, request: &Value) -> io::Result<Value> {
    let mut session = Session::open(root, request, Platform::Signoz)?;
    let outcome = bootstrap(&mut session);
    session.finish(outcome, SCOPE)
}

/// Replays actual envelopes with explicitly supplied synthetic setup/rollout observations.
pub fn replay(request: &Value) -> io::Result<Value> {
    struct Saved<'a> {
        request: &'a Value,
        files: serde_json::Map<String, Value>,
        calls: Vec<Value>,
        probes: usize,
        rollouts: usize,
        tick: std::cell::Cell<u64>,
    }
    fn output(value: &Value) -> io::Result<Output> {
        serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))
    }
    impl Native for Saved<'_> {
        fn command(&mut self, args: &[String], _: Duration) -> io::Result<Output> {
            self.calls.push(json!({"tool":"kubectl","args":args}));
            match args[0].as_str() {
                "wait" => output(&self.request["migration"]),
                "get" => Ok(Output {
                    exit: 0,
                    stdout: self
                        .request
                        .get("statefulset")
                        .ok_or_else(|| invalid("Missing StatefulSet observation"))?
                        .to_string(),
                    stderr: String::new(),
                }),
                "rollout" => {
                    let index = self.rollouts;
                    self.rollouts += 1;
                    output(&self.request["rollouts"][index])
                }
                "exec" => {
                    let round = self.probes / 3;
                    let signal = ["metrics", "logs", "traces"][self.probes % 3];
                    self.probes += 1;
                    let row = &self.request["probe_rounds"][round][(self.probes - 1) % 3];
                    if row["signal"] != signal {
                        return Err(invalid("Missing or foreign empty signal probe"));
                    }
                    output(row)
                }
                _ => Err(invalid("Unexpected native bootstrap command")),
            }
        }
        fn upgrade(&mut self) -> io::Result<Output> {
            self.calls.push(json!({"tool":"helm"}));
            output(&self.request["helm"])
        }
        fn text(&mut self, name: &str, value: &str) -> io::Result<()> {
            self.files.insert(name.into(), json!(value));
            Ok(())
        }
        fn clock(&self) -> Duration {
            let tick = self.tick.get();
            self.tick.set(tick + 20);
            Duration::from_secs(tick)
        }
        fn pause(&mut self) {}
    }
    let mut saved = Saved {
        request,
        files: Default::default(),
        calls: Vec::new(),
        probes: 0,
        rollouts: 0,
        tick: Default::default(),
    };
    let outcome = match bootstrap(&mut saved) {
        Ok(()) => json!({"passed":true}),
        Err(e) => json!({"passed":false,"error":e.to_string()}),
    };
    Ok(json!({"files":saved.files,"calls":saved.calls,"outcome":outcome}))
}
