//! Serial fault/scale workflows; Go retains the independent full-body oracle.
use crate::{NativeResult, lab::Lab, policy, process::success, state};
use chrono::{DateTime, SecondsFormat, Timelike, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
fn now() -> NativeResult<String> {
    let t = SystemTime::now().duration_since(UNIX_EPOCH)?;
    Ok(
        DateTime::<Utc>::from_timestamp(t.as_secs() as i64, t.subsec_nanos())
            .ok_or("Invalid wall clock")?
            .to_rfc3339_opts(SecondsFormat::Micros, false),
    )
}
fn time(v: &str) -> NativeResult<DateTime<chrono::FixedOffset>> {
    let parsed = DateTime::parse_from_rfc3339(v)?;
    // Preserve datetime.fromisoformat's microsecond boundary semantics.
    Ok(parsed
        .with_nanosecond(parsed.nanosecond() / 1000 * 1000)
        .ok_or("Invalid timestamp precision")?)
}
fn seconds(begin: &str, end: &str) -> NativeResult<f64> {
    Ok((time(end)? - time(begin)?)
        .num_microseconds()
        .ok_or("Clock overflow")? as f64
        / 1e6)
}
fn read(path: &Path) -> NativeResult<Vec<u8>> {
    state::real_tree(path.parent().ok_or("Missing evidence parent")?, false)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() > 32 * 1024 * 1024 {
        return Err("Invalid or oversized evidence file".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(before.len())
        .read_to_end(&mut bytes)?;
    let after = fs::symlink_metadata(path)?;
    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || bytes.len() as u64 != before.len()
        || after.len() < before.len()
        || after.file_type().is_symlink()
    {
        return Err("Evidence changed during read".into());
    }
    if bytes.contains(&0) {
        return Err("Raw NUL in evidence".into());
    }
    Ok(bytes)
}
fn load(path: &Path) -> NativeResult<Value> {
    Ok(serde_json::from_slice(&read(path)?)?)
}
fn save(path: &Path, value: &Value) -> NativeResult<()> {
    state::real_tree(path.parent().ok_or("Missing output parent")?, false)?;
    let temp = path.with_file_name(format!(".controller-{}", state::unique_name()?));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let outcome = (|| -> NativeResult<()> {
        serde_json::to_writer_pretty(&mut f, value)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::hard_link(&temp, path)?;
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    let cleanup = fs::remove_file(temp);
    outcome?;
    cleanup?;
    Ok(())
}
fn call(lab: &Lab, action: &str, mut q: Value) -> NativeResult<Value> {
    q["action"] = json!(action);
    lab.execute(&q)
}
fn query(lab: &Lab, front: &str, sql: &str) -> NativeResult<Value> {
    call(lab, "query", json!({"service":front,"sql":sql}))
}
fn compose(lab: &Lab, args: Value) -> NativeResult<()> {
    call(lab, "compose", json!({"args":args}))?;
    Ok(())
}
fn pause(lab: &Lab, seconds: u64) -> NativeResult<()> {
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until {
        lab.runner.check()?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
fn inspect(lab: &Lab, service: &str, before: Option<&Value>, same: bool) -> NativeResult<Value> {
    let mut q = json!({"service":service,"running":true,"same_process":same});
    if let Some(old) = before {
        q["before"] = old.clone();
    }
    call(lab, "inspect", q)
}
struct Actor {
    request: Value,
    row: Option<Value>,
}
impl Actor {
    fn reserve(lab: &Lab, case: &str, service: &str) -> NativeResult<Self> {
        let token =
            format!("{:x}", Sha256::digest(state::unique_name()?.as_bytes()))[..32].to_owned();
        Ok(Self {
            request: json!({"case":case,"service":service,"token":token,"name":format!("{}-{service}-{case}",lab.project)}),
            row: None,
        })
    }
    fn start(&mut self, lab: &Lab) -> NativeResult<()> {
        self.row = Some(call(lab, "start-actor", self.request.clone())?);
        Ok(())
    }
    fn request(&self) -> Value {
        let mut q = self.request.clone();
        if let Some(row) = &self.row {
            q["before"] = row.clone();
        }
        q
    }
    fn alive(&self, lab: &Lab) -> NativeResult<()> {
        let mut q = self.request();
        q["running"] = json!(true);
        call(lab, "inspect", q)?;
        Ok(())
    }
    fn finish(&self, lab: &Lab) -> NativeResult<()> {
        call(lab, "finish-actor", self.request())?;
        Ok(())
    }
    fn stop(&self, lab: &Lab) -> NativeResult<()> {
        call(lab, "stop-actor", self.request())?;
        Ok(())
    }
}
struct Observer {
    actor: Actor,
    case: String,
    markers: Vec<Value>,
    reporter: Reporter,
}
struct Reporter {
    program: PathBuf,
    source: String,
    binary: String,
}
fn hash(path: &Path) -> NativeResult<String> {
    let bytes = read_large_regular(path)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn read_large_regular(path: &Path) -> NativeResult<Vec<u8>> {
    state::real_tree(path.parent().ok_or("Missing program parent")?, false)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() > 128 * 1024 * 1024 {
        return Err("Unowned phase reporter".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(before.len() + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if named.file_type().is_symlink()
        || before.dev() != named.dev()
        || before.ino() != named.ino()
        || bytes.len() as u64 != before.len()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err("Phase reporter changed during read".into());
    }
    Ok(bytes)
}
impl Reporter {
    fn source(root: &Path) -> NativeResult<String> {
        let mut h = Sha256::new();
        let source = root.join("scripts/observation-report");
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/acknowledgements.rs",
            "src/disruption.rs",
            "src/operator.rs",
            "src/region.rs",
            "src/tests.rs",
        ] {
            h.update(name.as_bytes());
            h.update([0]);
            h.update(read_large_regular(&source.join(name))?);
            h.update([0]);
        }
        Ok(format!("{:x}", h.finalize()))
    }
    fn new(root: &Path) -> NativeResult<Self> {
        let program = root.join(".build/observation-report/debug/greptime-observation-report");
        let source = Self::source(root)?;
        let binary = hash(&program)?;
        if source != env!("PHASE_SOURCE_SHA256") || binary != env!("PHASE_BINARY_SHA256") {
            return Err("Rebuild controller and phase reporter together".into());
        }
        let receipt = success(
            crate::process::Runner::new(root.to_owned())?.run(
                std::process::Command::new(&program).arg("--source-sha256"),
                15,
            )?,
            "Phase source handshake",
        )?;
        if receipt != source {
            return Err("Stale compiled phase reporter".into());
        }
        Ok(Self {
            program,
            source,
            binary,
        })
    }
    fn check(&self, root: &Path) -> NativeResult<()> {
        if Self::source(root)? != self.source || hash(&self.program)? != self.binary {
            return Err("Phase reporter changed during operation".into());
        }
        let receipt = success(
            crate::process::Runner::new(root.to_owned())?.run(
                std::process::Command::new(&self.program).arg("--source-sha256"),
                15,
            )?,
            "Phase source handshake",
        )?;
        if receipt != self.source {
            return Err("Stale compiled phase reporter".into());
        }
        Ok(())
    }
}
fn require_healthy_writes(report: &Value) -> NativeResult<()> {
    for phase in ["before", "after"] {
        let metrics = &report["phases"][phase];
        if !metrics["write_acked_requests"]
            .as_u64()
            .is_some_and(|n| n > 0)
            || !metrics["write_acked_rows"].as_u64().is_some_and(|n| n > 0)
        {
            return Err(format!("No acknowledged live writes in healthy {phase} phase; running actors alone do not prove progress").into());
        }
    }
    Ok(())
}
impl Observer {
    fn new(lab: &Lab, case: &str) -> NativeResult<Self> {
        Ok(Self {
            actor: Actor::reserve(lab, case, "observer")?,
            case: case.into(),
            markers: vec![json!({"phase":"before","at":now()?})],
            reporter: Reporter::new(&lab.root)?,
        })
    }
    fn mark(&mut self, phase: &str) -> NativeResult<()> {
        self.markers.push(json!({"phase":phase,"at":now()?}));
        Ok(())
    }
    fn progress(&self, lab: &Lab) -> NativeResult<()> {
        let until = Instant::now() + Duration::from_secs(180);
        let path = lab.root.join(format!("results/reads-{}.jsonl", self.case));
        let after = time(self.markers.last().unwrap()["at"].as_str().unwrap())?;
        while Instant::now() < until {
            self.actor.alive(lab)?;
            match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => {
                    let bytes = read(&path)?;
                    let complete = bytes
                        .iter()
                        .rposition(|b| *b == b'\n')
                        .map_or(&[][..], |n| &bytes[..=n]);
                    let mut count = 0;
                    for line in complete.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                        let row: Value = serde_json::from_slice(line)?;
                        if row["outcome"] == "ok"
                            && time(row["at"].as_str().ok_or("Missing reader timestamp")?)? > after
                        {
                            count += 1;
                        }
                    }
                    if count >= 3 {
                        return Ok(());
                    }
                }
            }
            pause(lab, 1)?;
        }
        Err("No three successful live reads before deadline".into())
    }
    fn finish(&self, lab: &Lab) -> NativeResult<Value> {
        stop_marker(lab, &self.case)?;
        self.actor.finish(lab)?;
        self.reporter.check(&lab.root)?;
        let bounds = json!({"markers":self.markers,"finished_at":now()?});
        let path = lab
            .root
            .join("results/controller-attempts")
            .join(format!("{}-bounds.json", state::unique_name()?));
        save(&path, &bounds)?;
        let result = success(
            lab.runner.run_input(
                std::process::Command::new(&self.reporter.program)
                    .arg(lab.root.join(format!("results/fault-{}.jsonl", self.case)))
                    .arg(lab.root.join(format!("results/reads-{}.jsonl", self.case))),
                30,
                fs::File::open(&path)?,
            )?,
            "Independent phase report",
        )?;
        self.reporter.check(&lab.root)?;
        let report: Value = serde_json::from_str(&result)?;
        save(
            &lab.root
                .join(format!("results/{}-observations.json", self.case)),
            &report,
        )?;
        require_healthy_writes(&report)?;
        if !report["contract_failures"]
            .as_array()
            .ok_or("Invalid phase verdict")?
            .is_empty()
        {
            return Err("Independent reader found a contract failure".into());
        }
        Ok(report)
    }
}
fn stop_marker(lab: &Lab, case: &str) -> NativeResult<()> {
    let path = lab.root.join(format!("results/stop-{case}"));
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?
                .sync_all()?;
        }
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => (),
        _ => return Err("Unowned stop marker".into()),
    }
    Ok(())
}
fn migrate(lab: &Lab, region: u64, source: u64, target: u64) -> NativeResult<()> {
    query(
        lab,
        "front0",
        &format!("ADMIN migrate_region({region},{source},{target},120)"),
    )?;
    let until = Instant::now() + Duration::from_secs(180);
    while Instant::now() < until {
        let rows = query(
            lab,
            "front0",
            &format!(
                "SELECT peer_id,status FROM information_schema.region_peers WHERE region_id={region}"
            ),
        )?;
        if policy::evaluate("migration", &json!({"rows":rows,"target":target}))? == true {
            return Ok(());
        }
        pause(lab, 1)?;
    }
    Err("Migration timeout".into())
}
const FLEET: &str = "SELECT region_id,peer_id,status FROM information_schema.region_peers WHERE table_name='fleet_load'";
fn routes(
    lab: &Lab,
    regions: &Value,
    excluded: Option<u64>,
    writer: &Actor,
) -> NativeResult<Value> {
    let until = Instant::now() + Duration::from_secs(300);
    while Instant::now() < until {
        let rows = query(lab, "front1", FLEET)?;
        let mut request = json!({"rows":rows,"regions":regions});
        if let Some(peer) = excluded {
            request["excluded"] = json!(peer);
        }
        if policy::evaluate("routes", &request)?["ready"] == true {
            return Ok(rows);
        }
        writer.alive(lab)?;
        pause(lab, 2)?;
    }
    Err("Region routes did not recover".into())
}
fn verify(lab: &Lab, case: &str) -> NativeResult<()> {
    compose(
        lab,
        json!([
            "run",
            "--rm",
            "-e",
            format!("FAULT_CASE={case}"),
            "client",
            "verify-fault"
        ]),
    )?;
    compose(lab, json!(["run", "--rm", "client", "verify"]))
}
fn lock(root: &Path) -> NativeResult<fs::File> {
    let path = root.join("results/controller.lock");
    state::real_tree(path.parent().unwrap(), false)?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { nix::libc::getuid() }
        || metadata.mode() & 0o077 != 0
        || unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB) }
            != 0
    {
        return Err("Another operational controller owns this lifecycle".into());
    }
    let named = fs::symlink_metadata(path)?;
    if named.file_type().is_symlink()
        || named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
    {
        return Err("Controller lock changed during admission".into());
    }
    Ok(file)
}
pub(crate) fn acknowledgement_window(
    path: &Path,
    started_at: &str,
    finished_at: &str,
) -> NativeResult<(u64, Option<f64>)> {
    let bytes = read(path)?;
    if !bytes.ends_with(b"\n") {
        return Err("Truncated writer journal".into());
    }
    let started = time(started_at)?;
    let finished = time(finished_at)?;
    if finished < started {
        return Err("Reversed fault interval".into());
    }
    let mut acknowledged_rows = 0u64;
    let mut first_ack = None;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let row: Value = serde_json::from_slice(line)?;
        if row["stage"] != "ack" {
            continue;
        }
        let timestamp = row["at"].as_str().ok_or("Missing ACK timestamp")?;
        let at = time(timestamp)?;
        if at < started {
            continue;
        }
        if first_ack.is_none() {
            first_ack = Some(seconds(started_at, timestamp)?);
        }
        if at <= finished {
            // The Go recovery writer commits exactly 100 rows per ACK.
            acknowledged_rows = acknowledged_rows
                .checked_add(100)
                .ok_or("ACK count overflow")?;
        }
    }
    Ok((acknowledged_rows, first_ack))
}

fn run_fault(
    lab: &Lab,
    case: &str,
    observer: &mut Observer,
    writer: &Actor,
    restore: &mut Option<(String, Value)>,
) -> NativeResult<Value> {
    let initial = query(lab, "front1", FLEET)?;
    let selected = policy::evaluate("fault-target", &json!({"rows":initial}))?;
    let target = selected["target"].as_u64().unwrap();
    let service = format!("data{target}");
    let victim = inspect(lab, &service, None, false)?;
    let mut survivors = Vec::new();
    for name in (0..3)
        .filter(|p| *p != target)
        .map(|p| format!("data{p}"))
        .chain(["front0".into(), "front1".into()])
    {
        survivors.push((name.clone(), inspect(lab, &name, None, false)?));
    }
    observer.mark("operation")?;
    let start = Instant::now();
    let fault_begin = now()?;
    *restore = Some((service.clone(), victim.clone()));
    call(
        lab,
        "mutate",
        json!({"operation":"kill","service":service,"before":victim,"running":true,"same_process":true}),
    )?;
    pause(lab, 30)?;
    routes(lab, &selected["regions"], Some(target), writer)?;
    let failover = start.elapsed().as_secs_f64();
    let fault_end = now()?;
    if case == "disk" {
        let volume = call(lab, "volume", json!({"service":service,"before":victim}))?;
        call(
            lab,
            "remove-volume",
            json!({"case":case,"service":service,"before":victim,"before_volume":volume}),
        )?;
        call(
            lab,
            "restore-victim",
            json!({"case":case,"service":service,"before":victim}),
        )?;
    } else {
        call(
            lab,
            "restore-victim",
            json!({"case":case,"service":service,"before":victim}),
        )?;
    }
    *restore = None;
    let placement = routes(lab, &selected["regions"], None, writer)?;
    let native = start.elapsed().as_secs_f64();
    pause(lab, 5)?;
    writer.alive(lab)?;
    observer.mark("after")?;
    observer.progress(lab)?;
    stop_marker(lab, case)?;
    writer.finish(lab)?;
    let observations = observer.finish(lab)?;
    verify(lab, case)?;
    for (name, row) in &survivors {
        inspect(lab, name, Some(row), true)?;
    }
    let (acknowledged_rows, first_ack) = acknowledgement_window(
        &lab.root.join(format!("results/fault-{case}.jsonl")),
        &fault_begin,
        &fault_end,
    )?;
    Ok(json!({
        "case": case,
        "observations": observations,
        "failed_datanode": target,
        "minimum_hold_seconds": 30,
        "observed_hold_seconds": seconds(&fault_begin, &fault_end)?,
        "native_failover_seconds": failover,
        "acknowledged_rows_during_hold": acknowledged_rows,
        "first_ack_after_injection_seconds": first_ack,
        "native_routes_ready_seconds": native,
        "final_verified_seconds": start.elapsed().as_secs_f64(),
        "placement_after": placement,
        "survivors_unchanged": survivors.len(),
        "reconciliation": load(&lab.root.join(format!("results/fault-{case}-reconciliation.json")))?,
    }))
}

fn run_scale(
    lab: &Lab,
    case: &str,
    observer: &mut Observer,
    writer: &Actor,
) -> NativeResult<Value> {
    observer.mark("operation")?;
    let start = Instant::now();
    let direction = if case == "scale-out" {
        "out"
    } else if case == "scale-in" {
        "in"
    } else {
        return Err("Unknown operational case".into());
    };
    let mut departing = Vec::new();
    let rows = if direction == "out" {
        compose(
            lab,
            json!(["--profile", "scale", "up", "-d", "--wait", "data3", "data4"]),
        )?;
        query(
            lab,
            "front0",
            "SELECT region_id,peer_id FROM information_schema.region_peers WHERE table_name='fleet_load' ORDER BY region_id",
        )?
    } else {
        for name in ["data3", "data4"] {
            departing.push((name, inspect(lab, name, None, false)?));
        }
        query(
            lab,
            "front0",
            "SELECT region_id,peer_id FROM information_schema.region_peers WHERE peer_id>=3",
        )?
    };
    let plan = policy::evaluate("scale-plan", &json!({"direction":direction,"rows":rows}))?;
    for row in plan.as_array().unwrap() {
        migrate(
            lab,
            row[0].as_u64().unwrap(),
            row[1].as_u64().unwrap(),
            row[2].as_u64().unwrap(),
        )?;
    }
    if direction == "in" {
        policy::evaluate(
            "drained",
            &json!({"rows":query(lab,"front0","SELECT region_id FROM information_schema.region_peers WHERE peer_id>=3")?}),
        )?;
        for (name, row) in departing {
            call(
                lab,
                "mutate",
                json!({"operation":"stop","service":name,"before":row,"running":true,"same_process":true}),
            )?;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    pause(lab, 5)?;
    writer.alive(lab)?;
    observer.mark("after")?;
    observer.progress(lab)?;
    stop_marker(lab, case)?;
    writer.finish(lab)?;
    let observations = observer.finish(lab)?;
    verify(lab, case)?;
    Ok(json!({
        "observations": observations,
        "transition": if direction == "out" { "3 -> 5" } else { "5 -> 3" },
        "migration_seconds": elapsed,
        "regions": query(lab, "front0", "SELECT table_name,region_id,peer_id,status FROM information_schema.region_peers")?,
        "reconciliation": load(&lab.root.join(format!("results/fault-{case}-reconciliation.json")))?,
    }))
}

pub fn run(root: &Path, project: &str, case: &str) -> NativeResult<()> {
    if !["process", "disk", "scale-out", "scale-in"].contains(&case) {
        return Err("Unknown operational case".into());
    }
    let _reporter = Reporter::new(root)?;
    let _lock = lock(root)?;
    let lab = Lab::new(&json!({"root":root,"project":project}))?;
    call(&lab, "begin-case", json!({"case":case}))?;
    let mut observer = Observer::new(&lab, case)?;
    let mut writer = Actor::reserve(&lab, case, "client")?;
    let mut restore: Option<(String, Value)> = None;
    let outcome = (|| -> NativeResult<Value> {
        observer.actor.start(&lab)?;
        writer.start(&lab)?;
        observer.progress(&lab)?;
        pause(&lab, 8)?;
        writer.alive(&lab)?;
        match case {
            "process" | "disk" => run_fault(&lab, case, &mut observer, &writer, &mut restore),
            "scale-out" | "scale-in" => run_scale(&lab, case, &mut observer, &writer),
            _ => Err("Unknown operational case".into()),
        }
    })();
    lab.recovery();
    let mut failures = Vec::new();
    if let Err(e) = stop_marker(&lab, case) {
        failures.push(e.to_string());
    }
    if let Err(e) = observer.actor.stop(&lab) {
        failures.push(e.to_string());
    }
    if let Some((service, row)) = restore
        && let Err(e) = call(
            &lab,
            "restore-victim",
            json!({"case":case,"service":service,"before":row}),
        )
    {
        failures.push(e.to_string());
    }
    if let Err(e) = writer.stop(&lab) {
        failures.push(e.to_string());
    }
    let report = match outcome {
        Err(e) => {
            let receipt = json!({"case":case,"verified":false,"error":e.to_string(),"cleanup_errors":failures});
            if let Err(publication) = save(
                &root
                    .join("results/controller-attempts")
                    .join(format!("{}-failed.json", state::unique_name()?)),
                &receipt,
            ) {
                eprintln!("Preserving the failed outcome also failed: {publication}");
            }
            return Err(e);
        }
        Ok(report) => report,
    };
    if !failures.is_empty() {
        return Err(format!("Cleanup failed: {}", failures.join("; ")).into());
    }
    lab.runner.check()?;
    let file = if case.starts_with("scale-") {
        format!("{case}-result.json")
    } else {
        format!("fault-{case}-result.json")
    };
    save(&root.join("results").join(file), &report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn green_readers_cannot_qualify_ambiguous_only_writers() {
        let mut report = json!({"contract_failures":[],"phases":{"before":{"read_ok":3,"write_acked_requests":0,"write_acked_rows":0,"write_ambiguous_requests":10},"after":{"read_ok":3,"write_acked_requests":0,"write_acked_rows":0,"write_ambiguous_requests":10}}});
        assert!(require_healthy_writes(&report).is_err());
        for phase in ["before", "after"] {
            report["phases"][phase]["write_acked_requests"] = json!(1);
            report["phases"][phase]["write_acked_rows"] = json!(100);
        }
        assert!(require_healthy_writes(&report).is_ok());
        report["phases"]["after"]["write_acked_rows"] = json!(0);
        assert!(require_healthy_writes(&report).is_err());
    }
    #[test]
    fn acknowledgement_window_preserves_legacy_microsecond_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.as_path().join("writer.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:00.9Z\"}\n",
                "{\"stage\":\"attempt\",\"at\":\"2026-11-15T00:00:01.1Z\"}\n",
                "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:01.25Z\"}\n",
                "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:02.000000999Z\"}\n",
                "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:03Z\"}\n",
            ),
        )
        .unwrap();
        assert_eq!(
            acknowledgement_window(&path, "2026-11-15T00:00:01Z", "2026-11-15T00:00:02Z").unwrap(),
            (200, Some(0.25))
        );
        assert_eq!(
            acknowledgement_window(&path, "2026-11-15T00:00:02.5Z", "2026-11-15T00:00:02.75Z")
                .unwrap(),
            (0, Some(0.5))
        );
    }

    #[test]
    fn incomplete_journal_and_reversed_window_refuse() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.as_path().join("writer.jsonl");
        fs::write(&path, "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:01Z\"}").unwrap();
        assert!(
            acknowledgement_window(&path, "2026-11-15T00:00:00Z", "2026-11-15T00:00:02Z").is_err()
        );
        fs::write(
            &path,
            "{\"stage\":\"ack\",\"at\":\"2026-11-15T00:00:01Z\"}\n",
        )
        .unwrap();
        assert!(
            acknowledgement_window(&path, "2026-11-15T00:00:02Z", "2026-11-15T00:00:00Z").is_err()
        );
    }

    #[test]
    fn source_receipt_rejects_linked_inputs() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let source = root.as_path().join("source");
        let linked = root.as_path().join("linked");
        fs::write(&source, b"pinned source").unwrap();
        symlink(&source, &linked).unwrap();
        assert_eq!(read_large_regular(&source).unwrap(), b"pinned source");
        assert!(read_large_regular(&linked).is_err());
    }

    #[test]
    fn report_publication_preserves_existing_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.as_path().join("result.json");
        save(&path, &json!({"passed": false})).unwrap();
        let original = fs::read(&path).unwrap();
        assert!(save(&path, &json!({"passed": true})).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(root.as_path()).unwrap().count(), 1);
    }

    #[test]
    fn lock_requires_private_regular_file_and_excludes_other_controllers() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.as_path().join("results")).unwrap();
        let held = lock(root.as_path()).unwrap();
        assert!(lock(root.as_path()).is_err());
        drop(held);
        // Parallel process tests may briefly inherit this descriptor between
        // fork and exec; CLOEXEC releases it before their command can run.
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if lock(root.as_path()).is_ok() {
                break;
            }
            assert!(
                Instant::now() < until,
                "lock did not become available: {:?}",
                lock(root.as_path()).err()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        fs::set_permissions(
            root.as_path().join("results/controller.lock"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(lock(root.as_path()).is_err());
    }
}
