//! Serial fault phases; mutation, actors and independent oracles have separate owners.
use crate::{
    NativeResult,
    actors::{Actor, stop_marker},
    oracles::{Policy, Reporter, barrier, fresh_progress, ready},
    records, state,
    storage::{loss_marker, recover_disk, remove_disk, restore_process},
    transport::{Lab, PEERS},
};
use chrono::{DateTime, FixedOffset, SecondsFormat, Timelike};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::Path,
    time::{Duration, Instant},
};
pub(crate) fn stamp() -> NativeResult<String> {
    Ok(records::now()?.to_rfc3339_opts(SecondsFormat::Micros, false))
}
pub(crate) fn timestamp(value: &str) -> NativeResult<DateTime<FixedOffset>> {
    let parsed = DateTime::parse_from_rfc3339(value)?;
    Ok(parsed
        .with_nanosecond(parsed.nanosecond() / 1000 * 1000)
        .ok_or("Invalid timestamp precision")?)
}
pub(crate) fn pause(lab: &Lab, seconds: u64) -> NativeResult<()> {
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until {
        lab.runner.check()?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
pub(crate) fn outage_cutoff(fenced_at: &str) -> NativeResult<String> {
    Ok((timestamp(fenced_at)? + chrono::Duration::seconds(12)).to_rfc3339())
}
fn lock(root: &Path) -> NativeResult<fs::File> {
    if root != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap() {
        return Err("Expected the owned example root".into());
    }
    state::real_tree(&root.join("results"), false)?;
    let path = root.join("results/controller.lock");
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)?;
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { nix::libc::getuid() }
        || metadata.mode() & 0o077 != 0
        || unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB) }
            != 0
    {
        return Err("Another or unowned Qdrant controller lock".into());
    }
    let current = fs::symlink_metadata(path)?;
    if current.file_type().is_symlink()
        || current.ino() != metadata.ino()
        || current.dev() != metadata.dev()
    {
        return Err("Controller lock pathname changed during admission".into());
    }
    Ok(file)
}

pub(crate) fn wait<T>(
    lab: &Lab,
    description: &str,
    seconds: u64,
    mut observe: impl FnMut() -> NativeResult<Option<T>>,
) -> NativeResult<T> {
    let mut until = Instant::now() + Duration::from_secs(seconds);
    struct Deadline<'a> {
        lab: &'a Lab,
        previous: Option<Instant>,
    }
    impl Drop for Deadline<'_> {
        fn drop(&mut self) {
            self.lab.set_deadline(self.previous);
        }
    }
    let previous = lab.set_deadline(Some(until));
    if let Some(previous) = previous {
        until = until.min(previous);
        lab.set_deadline(Some(until));
    }
    let _deadline = Deadline { lab, previous };
    let mut last = None;
    while Instant::now() < until {
        match observe() {
            Ok(Some(value)) if Instant::now() < until => return Ok(value),
            Ok(Some(_)) => {
                return Err(format!("Deadline exceeded before {description} completed").into());
            }
            Ok(None) => (),
            Err(error)
                if error
                    .downcast_ref::<crate::transport::ApiUnavailable>()
                    .is_some() =>
            {
                last = Some(error.to_string())
            }
            Err(error) => return Err(error),
        }
        pause(lab, 2)?;
    }
    Err(format!("Deadline exceeded: {description}; last API refusal: {last:?}").into())
}
fn verify(lab: &Lab, case: &str, full: bool) -> NativeResult<()> {
    let path = lab.root.join("results/recovery-history.json");
    for name in ["recovery-history", "physical-placement"] {
        let previous = lab.root.join(format!("results/{name}.json"));
        if records::present(&previous)? {
            records::read(&previous)?;
            fs::rename(
                &previous,
                lab.root.join(format!(
                    "results/{name}-before-{case}-{}.json",
                    state::unique_name()?
                )),
            )?;
        }
    }
    let mut actor = Actor::new(case, "vector-workload")?;
    let outcome = (|| {
        actor.start(lab, &[if full { "verify" } else { "verify-recovery" }])?;
        actor.finish(lab, 900)
    })();
    let cleanup = actor.stop(lab);
    let launch_path = lab
        .root
        .join(format!("results/{case}-vector-workload-launch.json"));
    let publication = match fs::symlink_metadata(&launch_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => (|| {
            records::save(
                &lab.root
                    .join(format!("results/{case}-verifier-closure.json")),
                &json!({"launch":records::load(&launch_path)?,"stopped":cleanup.is_ok(),"cleanup_error":cleanup.as_ref().err().map(|error|error.to_string())}),
            )
        })(),
    };
    if let Err(error) = &publication {
        eprintln!("Preserving verifier closure also failed: {error}");
    }
    if let Err(error) = &cleanup
        && let Err(publication) = records::remote_fence(&lab.root, case, &error.to_string())
    {
        eprintln!("Preserving unresolved remote closure also failed: {publication}");
    }
    outcome?;
    cleanup?;
    publication?;
    let report = records::load(&path)?;
    if report["missing_acknowledged"] != 0
        || report["wrong_values_or_routing"] != 0
        || (full && report["full_baseline"] != true)
    {
        return Err("Independent full-body recovery verification failed".into());
    }
    Ok(())
}

fn prior_verifiers_closed(root: &Path, case: &str) -> NativeResult<()> {
    let exact = format!("{case}-vector-workload-launch.json");
    let prefix = format!("{case}-recover-");
    for entry in fs::read_dir(root.join("results"))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("Non-UTF8 evidence name")?;
        if name != exact
            && !(name.starts_with(&prefix) && name.ends_with("-vector-workload-launch.json"))
        {
            continue;
        }
        let attempt = name.strip_suffix("-vector-workload-launch.json").unwrap();
        let closure =
            records::load(&root.join(format!("results/{attempt}-verifier-closure.json")))?;
        if closure["stopped"] != true || closure["launch"] != records::load(&entry.path())? {
            return Err(
                "A prior verifier lacks matching stopped proof; manual diagnosis required".into(),
            );
        }
    }
    Ok(())
}
fn fresh_case(root: &Path) -> NativeResult<()> {
    if records::present(&root.join("results/controller-active.json"))?
        || records::present(&root.join("results/pending-replacement.json"))?
    {
        return Err(
            "Unfinished native case; preserve evidence and recover or diagnose it first".into(),
        );
    }
    Ok(())
}

pub fn run(root: &Path, mode: &str) -> NativeResult<()> {
    let _lock = lock(root)?;
    let active_path = root.join("results/controller-active.json");
    let pending_path = root.join("results/pending-replacement.json");
    if mode != "recover" {
        fresh_case(root)?;
    }
    let reporter = if mode == "recover" {
        None
    } else {
        Some(Reporter::new(root)?)
    };
    let runner = crate::process::Runner::new(root.to_owned())?;
    if let Some(reporter) = &reporter {
        reporter.check(root, &runner)?;
    }
    let policy = Policy::new(root, &runner)?;
    let lab = Lab::new(root, runner)?;
    if mode == "recover" {
        let active = records::load(&active_path)?;
        let pending = records::load(&pending_path)?;
        let case = active["case"].as_str().ok_or("Missing failed case")?;
        if case.is_empty()
            || case.len() > 100
            || !case
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            || active["root"] != root.to_string_lossy().as_ref()
            || active["endpoint"] != lab.endpoint()
            || active["mode"] != "disk"
            || active["source_sha256"] != env!("QDRANT_CONTROLLER_SOURCE")
            || active["daemon"] != lab.daemon()
            || pending["case"] != case
            || records::load(&root.join(format!("results/{case}-controller-closure.json")))?["workloads_stopped"]
                != true
        {
            return Err(
                "Failed case lacks proved workload closure; manual diagnosis required".into(),
            );
        }
        let original: crate::transport::Container =
            serde_json::from_value(active["victim"].clone())?;
        let pending_original: crate::transport::Container =
            serde_json::from_value(pending["original"].clone())?;
        original.unchanged(&pending_original, true)?;
        if active["old_peer_id"] != pending["old_peer_id"] {
            return Err("Pending replacement peer differs from the active case".into());
        }
        prior_verifiers_closed(root, case)?;
        let (pending, _, _) = recover_disk(&lab, &policy, &pending)?;
        verify(
            &lab,
            &format!("{case}-recover-{}", state::unique_name()?),
            true,
        )?;
        records::remove(&pending_path, &pending)?;
        records::remove(&active_path, &active)?;
        return Ok(());
    }
    ready(&lab, &policy)?;
    let case = format!(
        "{mode}-{}-{}",
        records::now()?.format("%Y%m%dT%H%M%S"),
        std::process::id()
    );
    let selection = policy.check(&lab, "target", &json!({"graph":lab.api("q0","GET","/cluster",&Value::Null)?,"mode":mode,"alternate":std::env::var("FAULT_SERVICE").ok().filter(|s|!s.is_empty())}))?;
    let target = selection["target"]
        .as_str()
        .ok_or("Missing failure target")?;
    let peer = selection["peer"]
        .as_u64()
        .ok_or("Missing original peer identity")?;
    let victim = lab.service(target)?;
    if !victim.running {
        return Err("Selected peer is not running".into());
    }
    let mut survivors = Vec::new();
    for host in PEERS {
        if host != target {
            survivors.push(lab.service(host)?);
        }
    }
    let active = json!({"case":case,"mode":mode,"root":root,"endpoint":lab.endpoint(),"old_peer_id":peer,"source_sha256":env!("QDRANT_CONTROLLER_SOURCE"),"daemon":lab.daemon(),"victim":victim});
    records::save(&active_path, &active)?;
    let mut writer = Actor::new(&case, "writer")?;
    let mut reader = Actor::new(&case, "reader")?;
    let mut markers = vec![json!({"phase":"before","at":stamp()?})];
    let mut pending = None;
    let mut injected = false;
    let outcome = (|| -> NativeResult<Value> {
        reader.start(&lab, &[])?;
        writer.start(&lab, &[])?;
        fresh_progress(
            &lab,
            &case,
            &writer,
            &reader,
            markers[0]["at"].as_str().unwrap(),
        )?;
        let began = Instant::now();
        markers.push(json!({"phase":"outage","at":stamp()?}));
        let current = lab.inspect_id(&victim.id, Some(target))?;
        victim.unchanged(&current, true)?;
        lab.bound()?;
        injected = true;
        lab.docker(
            &[
                "kill".into(),
                "--signal".into(),
                "SIGKILL".into(),
                victim.id.clone(),
            ],
            30,
        )?;
        let stopped = lab.inspect_id(&victim.id, Some(target))?;
        victim.unchanged(&stopped, true)?;
        if stopped.running {
            return Err("Failed peer was not fenced".into());
        }
        if mode == "disk" {
            let marker = loss_marker(&lab, &case, peer, &stopped)?;
            pending = Some(remove_disk(&lab, &marker)?);
        }
        let fenced_at = stamp()?;
        let outage_cutoff = outage_cutoff(&fenced_at)?;
        records::save(
            &root.join(format!("results/{case}-fault-established.json")),
            &json!({"at":fenced_at,"stopped":stopped,"disk_removed":pending.as_ref().is_some_and(|p|p["volume_removed"]==true),"fresh_progress_after":outage_cutoff,"max_client_operation_seconds":10,"inflight_margin_seconds":2}),
        )?;
        pause(&lab, 30)?;
        fresh_progress(&lab, &case, &writer, &reader, &outage_cutoff)?;
        markers.push(json!({"phase":"recovery","at":stamp()?}));
        let replacement = if let Some(marker) = &pending {
            let (updated, old, new) = recover_disk(&lab, &policy, marker)?;
            pending = Some(updated);
            json!([old, new])
        } else {
            restore_process(&lab, &victim)?;
            ready(&lab, &policy)?;
            Value::Null
        };
        barrier(&lab, &policy, &case)?;
        let mut unchanged = serde_json::Map::new();
        for original in &survivors {
            let current = lab.inspect_id(&original.id, Some(&original.service))?;
            original.unchanged(&current, true)?;
            if !current.running {
                return Err("Surviving peer stopped during recovery".into());
            }
            unchanged.insert(
                original.service.clone(),
                json!({"id":original.id,"started_at":original.started}),
            );
        }
        let elapsed = began.elapsed().as_secs_f64();
        markers.push(json!({"phase":"after","at":stamp()?}));
        fresh_progress(
            &lab,
            &case,
            &writer,
            &reader,
            markers.last().unwrap()["at"].as_str().unwrap(),
        )?;
        stop_marker(&lab, &case)?;
        writer.finish(&lab, 60)?;
        reader.finish(&lab, 60)?;
        let observations = reporter.as_ref().unwrap().report(&lab, &case, &markers)?;
        verify(&lab, &case, false)?;
        Ok(
            json!({"case":case,"recovery_policy":{"source_sha256":policy.source,"binary_sha256":policy.binary_sha},"target":target,"old_peer_id":peer,"replacement_peer_ids":replacement,"removed_volume":pending.as_ref().map(|p|p["volume"]["Name"].clone()),"survivors_unchanged":unchanged,"recovery_seconds_including_30s_hold":elapsed,"observations":observations,"reconciliation":records::load(&root.join("results/recovery-history.json"))?}),
        )
    })();
    lab.recovery();
    let mut failures = Vec::new();
    if let Err(error) = stop_marker(&lab, &case) {
        failures.push(error.to_string());
    }
    for actor in [&reader, &writer] {
        if let Err(error) = actor.stop(&lab) {
            failures.push(error.to_string());
        }
    }
    if mode != "disk"
        && injected
        && let Err(error) = restore_process(&lab, &victim)
    {
        failures.push(error.to_string());
    }
    if let Err(error) = records::save(
        &root.join(format!("results/{case}-controller-closure.json")),
        &json!({"workloads_stopped":failures.is_empty(),"cleanup_errors":failures}),
    ) {
        failures.push(format!("Publishing cleanup evidence failed: {error}"));
    }
    match outcome {
        Ok(report) if failures.is_empty() => {
            records::save(&root.join(format!("results/{case}-result.json")), &report)?;
            if let Some(pending) = pending {
                records::remove(&pending_path, &pending)?;
            }
            records::remove(&active_path, &active)?;
            Ok(())
        }
        result => {
            let error = result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| "Cleanup failed after recovery".into());
            if let Err(publication) = records::save(
                &root.join(format!("results/{case}-failure.json")),
                &json!({"case":case,"error":error,"cleanup_errors":failures}),
            ) {
                eprintln!("Preserving the original failed outcome also failed: {publication}");
            }
            Err(error.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_checkout_is_refused_before_filesystem_or_docker_work() {
        assert!(
            run(Path::new("/not-the-owned-qdrant-example"), "recover")
                .unwrap_err()
                .to_string()
                .contains("owned example root")
        );
    }
    #[test]
    fn dangling_output_link_is_refused_before_a_go_verifier_can_create_its_target() {
        let fixture = crate::projected::Fixture::new().unwrap();
        let outside = fixture.root.join("not-an-owned-report.json");
        std::os::unix::fs::symlink(&outside, fixture.root.join("results/recovery-history.json"))
            .unwrap();
        let error = verify(&fixture.lab, "dangling", true).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error),
            Some(nix::libc::ELOOP)
        );
        assert!(!outside.exists());
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
        fixture.install_make().unwrap();
        let output = std::process::Command::new("/usr/bin/make")
            .arg("test")
            .current_dir(&fixture.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Refuse linked verifier output"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("docker compose"));
        assert!(!outside.exists());
    }
    #[test]
    fn dangling_pending_marker_is_an_unfinished_case_not_an_absent_case() {
        let fixture = crate::projected::Fixture::new().unwrap();
        std::os::unix::fs::symlink(
            fixture.root.join("missing-marker-target.json"),
            fixture.root.join("results/pending-replacement.json"),
        )
        .unwrap();
        assert!(
            fresh_case(&fixture.root)
                .unwrap_err()
                .to_string()
                .contains("Unfinished")
        );
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn failed_fence_publication_cannot_hide_an_unclosed_prior_verifier() {
        let fixture = crate::projected::Fixture::new().unwrap();
        for (case, stopped, matching) in [
            ("missing", None, true),
            ("unclosed", Some(false), true),
            ("wrong-proof", Some(true), false),
            ("closed", Some(true), true),
        ] {
            let attempt = format!("{case}-recover-attempt");
            let launch = json!({"name":attempt,"token":"owned-token","service":"vector-workload"});
            records::save(
                &fixture
                    .root
                    .join(format!("results/{attempt}-vector-workload-launch.json")),
                &launch,
            )
            .unwrap();
            if let Some(stopped) = stopped {
                let proof = if matching {
                    launch.clone()
                } else {
                    json!({"name":"another-actor"})
                };
                records::save(
                    &fixture
                        .root
                        .join(format!("results/{attempt}-verifier-closure.json")),
                    &json!({"launch":proof,"stopped":stopped}),
                )
                .unwrap();
            }
            assert_eq!(
                prior_verifiers_closed(&fixture.root, case).is_ok(),
                stopped == Some(true) && matching,
                "{case}"
            );
        }
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn a_late_success_cannot_pass_a_phase_deadline() {
        let fixture = crate::projected::Fixture::new().unwrap();
        fixture
            .lab
            .set_deadline(Some(Instant::now() + Duration::from_millis(10)));
        let result = wait(&fixture.lab, "projected slow response", 30, || {
            std::thread::sleep(Duration::from_millis(25));
            Ok(Some(true))
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Deadline exceeded")
        );
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn outage_progress_uses_established_fence_not_a_delayed_kill_invocation() {
        let outage = "2026-12-05T00:00:00Z";
        let fenced = "2026-12-05T00:00:20Z";
        let cutoff = timestamp(&outage_cutoff(fenced).unwrap()).unwrap();
        let pre_fence = timestamp("2026-12-05T00:00:19Z").unwrap();
        assert!(pre_fence > timestamp(outage).unwrap() + chrono::Duration::seconds(10));
        assert!(pre_fence < cutoff);
        assert_eq!(cutoff, timestamp("2026-12-05T00:00:32Z").unwrap());
    }
}
