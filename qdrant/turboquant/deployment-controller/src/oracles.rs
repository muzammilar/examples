//! Existing native shard policy and independent phase/body observations.
use crate::{
    NativeResult,
    actors::Actor,
    process::success,
    records, state,
    transport::{COLLECTIONS, Lab, PEERS},
    workflow::{stamp, timestamp, wait},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
pub(crate) struct Policy {
    binary: PathBuf,
    pub(crate) source: String,
    pub(crate) binary_sha: String,
}
impl Policy {
    fn source(root: &Path) -> NativeResult<String> {
        let mut hash = Sha256::new();
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/main.rs",
            "src/policy.rs",
        ] {
            hash.update(records::digest(&root.join("shard-recovery").join(name))?.as_bytes());
        }
        Ok(format!("{:x}", hash.finalize()))
    }
    pub(crate) fn new(root: &Path, runner: &crate::process::Runner) -> NativeResult<Self> {
        let binary = root.join(".build/shard-recovery/debug/qdrant-shard-recovery");
        let result = Self {
            binary_sha: records::digest(&binary)?,
            binary,
            source: Self::source(root)?,
        };
        if result.local(root, runner, 30, "source-sha256", &json!({}))? != result.source
            || result.local(root, runner, 30, "protocol", &json!({}))? != "qdrant-shard-recovery/1"
        {
            return Err("Unexpected or stale native recovery policy".into());
        }
        Ok(result)
    }
    pub(crate) fn check(&self, lab: &Lab, mode: &str, request: &Value) -> NativeResult<Value> {
        self.local(&lab.root, &lab.runner, lab.budget(30)?, mode, request)
    }
    fn local(
        &self,
        root: &Path,
        runner: &crate::process::Runner,
        seconds: u64,
        mode: &str,
        request: &Value,
    ) -> NativeResult<Value> {
        if Self::source(root)? != self.source || records::digest(&self.binary)? != self.binary_sha {
            return Err("Recovery policy changed during case".into());
        }
        let input = root
            .join("results")
            .join(format!("controller-request-{}.json", state::unique_name()?));
        records::save(&input, request)?;
        let mut command = Command::new(&self.binary);
        command.arg(mode).env_clear();
        let output = success(
            runner.run_input(&mut command, seconds, fs::File::open(input)?)?,
            "Independent shard recovery policy",
        )?;
        if Self::source(root)? != self.source || records::digest(&self.binary)? != self.binary_sha {
            return Err("Recovery policy changed during call".into());
        }
        Ok(serde_json::from_str(&output)?)
    }
}

pub(crate) struct Reporter {
    program: PathBuf,
    binary: String,
    pub(crate) source: String,
}
impl Reporter {
    pub(crate) fn new(root: &Path) -> NativeResult<Self> {
        let program = root.join(".build/observation-report/debug/greptime-observation-report");
        state::real_tree(&root.join("scripts"), false)?;
        let link = root.join("scripts/observation-report");
        let expected = root
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("greptimedb/docker-compose-cluster/scripts/observation-report");
        if fs::read_link(&link)?
            != Path::new("../../../greptimedb/docker-compose-cluster/scripts/observation-report")
            || link.canonicalize()? != expected
        {
            return Err("Unexpected tracked phase reporter source".into());
        }
        let mut hash = Sha256::new();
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
            let path = expected.join(name);
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(records::read(&path)?);
            hash.update([0]);
        }
        Ok(Self {
            binary: records::digest(&program)?,
            program,
            source: format!("{:x}", hash.finalize()),
        })
    }
    pub(crate) fn check(&self, root: &Path, runner: &crate::process::Runner) -> NativeResult<()> {
        let current = Self::new(root)?;
        if current.binary != self.binary || current.source != self.source {
            return Err("Phase reporter changed during case".into());
        }
        let output = success(
            runner.run(
                Command::new(&self.program)
                    .arg("--source-sha256")
                    .env_clear(),
                15,
            )?,
            "Pinned phase reporter",
        )?;
        if output.trim() != self.source {
            return Err("Stale phase reporter executable".into());
        }
        Ok(())
    }
    pub(crate) fn report(&self, lab: &Lab, case: &str, markers: &[Value]) -> NativeResult<Value> {
        self.check(&lab.root, &lab.runner)?;
        let input = lab
            .root
            .join("results")
            .join(format!("{case}-phase-bounds.json"));
        records::save(&input, &json!({"markers":markers,"finished_at":stamp()?}))?;
        let mut command = Command::new(&self.program);
        command
            .arg(lab.root.join(format!("results/fault-{case}.jsonl")))
            .arg(lab.root.join(format!("results/reads-{case}.jsonl")))
            .env_clear();
        let output = success(
            lab.runner
                .run_input(&mut command, 120, fs::File::open(input)?)?,
            "Independent writer/reader phase report",
        )?;
        self.check(&lab.root, &lab.runner)?;
        let report: Value = serde_json::from_str(&output)?;
        records::save(
            &lab.root.join(format!("results/{case}-observations.json")),
            &report,
        )?;
        if !report["contract_failures"]
            .as_array()
            .ok_or("Invalid phase verdict")?
            .is_empty()
        {
            return Err("Independent reader observed a contract failure".into());
        }
        for phase in ["before", "after"] {
            if !report["phases"][phase]["write_acked_requests"]
                .as_u64()
                .is_some_and(|count| count > 0)
            {
                return Err("No acknowledged writes in a healthy phase".into());
            }
        }
        Ok(report)
    }
}

pub(crate) fn graphs(lab: &Lab) -> NativeResult<Value> {
    let mut result = serde_json::Map::new();
    for host in PEERS {
        result.insert(host.into(), lab.api(host, "GET", "/cluster", &Value::Null)?);
    }
    Ok(Value::Object(result))
}
pub(crate) fn collections(lab: &Lab, host: &str) -> NativeResult<Value> {
    let mut result = serde_json::Map::new();
    for name in COLLECTIONS {
        result.insert(
            name.into(),
            lab.api(
                host,
                "GET",
                &format!("/collections/{name}/cluster"),
                &Value::Null,
            )?,
        );
    }
    Ok(Value::Object(result))
}
pub(crate) fn ready(lab: &Lab, policy: &Policy) -> NativeResult<()> {
    wait(
        lab,
        "three peers and all physical shard copies",
        600,
        || {
            let mut state = serde_json::Map::new();
            let graphs = graphs(lab)?;
            for host in PEERS {
                state.insert(host.into(), collections(lab, host)?);
            }
            Ok(
                (policy.check(lab, "ready", &json!({"graphs":graphs,"collections":state}))?
                    == true)
                    .then_some(()),
            )
        },
    )
}

pub(crate) fn fresh_progress(
    lab: &Lab,
    case: &str,
    writer: &Actor,
    reader: &Actor,
    after: &str,
) -> NativeResult<()> {
    let after = timestamp(after)?;
    wait(
        lab,
        "fresh acknowledged writes and exact independent reads",
        180,
        || {
            writer.alive(lab)?;
            reader.alive(lab)?;
            let count = |path: PathBuf, field: &str, value: &str| -> NativeResult<usize> {
                if !records::present(&path)? {
                    return Ok(0);
                }
                let bytes = records::read(&path)?;
                let complete = bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(&[][..], |index| &bytes[..=index]);
                let mut count = 0;
                for line in complete
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                {
                    let row: Value = serde_json::from_slice(line)?;
                    if row[field] == value
                        && timestamp(row["at"].as_str().ok_or("Missing operation timestamp")?)?
                            > after
                    {
                        count += 1;
                    }
                }
                Ok(count)
            };
            let writes = count(
                lab.root.join(format!("results/fault-{case}.jsonl")),
                "stage",
                "ack",
            )?;
            let reads = count(
                lab.root.join(format!("results/reads-{case}.jsonl")),
                "outcome",
                "ok",
            )?;
            Ok((writes >= 3 && reads >= 3).then_some(()))
        },
    )
}

pub(crate) fn barrier(lab: &Lab, policy: &Policy, case: &str) -> NativeResult<()> {
    let frozen = policy.check(
        lab,
        "freeze",
        &json!({"path":lab.root.join(format!("results/fault-{case}.jsonl"))}),
    )?;
    records::save(
        &lab.root.join(format!("results/{case}-ack-barrier.json")),
        &frozen,
    )?;
    wait(
        lab,
        "frozen ACKs physically present on every replica",
        300,
        || {
            let mut clusters = serde_json::Map::new();
            for host in PEERS {
                clusters.insert(
                    host.into(),
                    lab.api(host, "GET", "/collections/turbo4/cluster", &Value::Null)?,
                );
            }
            let requests = policy.check(
                lab,
                "barrier-plan",
                &json!({"frozen":frozen,"clusters":clusters}),
            )?;
            let mut points = Vec::new();
            for request in requests.as_array().ok_or("Invalid barrier plan")? {
                points.push(lab.api(
                    request["host"].as_str().ok_or("Missing barrier host")?,
                    "POST",
                    &format!(
                        "/collections/turbo4/shards/{}/points",
                        request["shard_id"].as_u64().ok_or("Missing shard ID")?
                    ),
                    &json!({"ids":request["ids"],"with_payload":true,"with_vector":false}),
                )?);
            }
            Ok((policy.check(
                lab,
                "barrier",
                &json!({"requests":requests,"points":points}),
            )? == true)
                .then_some(()))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_reporter_source_link_is_refused_by_no_follow_before_target_open() {
        let fixture = crate::projected::Fixture::new().unwrap();
        let phase = fixture.install_phase_sources().unwrap();
        let path = phase.join("src/main.rs");
        let external = fixture.root.join("untracked-reporter.rs");
        fs::copy(&path, &external).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&external, &path).unwrap();
        let error = match Reporter::new(&fixture.root) {
            Ok(_) => panic!("linked source admitted"),
            Err(error) => error,
        };
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error),
            Some(nix::libc::ELOOP)
        );
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn stale_policy_is_refused_before_docker_or_api_transport() {
        let fixture = crate::projected::Fixture::new().unwrap();
        fixture.install_policy().unwrap();
        let path = fixture.root.join("shard-recovery/src/main.rs");
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"\n// changed fixture policy source\n")
            .unwrap();
        let error = match Policy::new(&fixture.root, &fixture.lab.runner) {
            Ok(_) => panic!("stale policy admitted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("stale"));
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn independent_wrong_read_remains_a_saved_failure() {
        let fixture = crate::projected::Fixture::new().unwrap();
        fixture.install_phase_binary().unwrap();
        let reporter = Reporter::new(&fixture.root).unwrap();
        let at = (records::now().unwrap() - chrono::Duration::seconds(1)).to_rfc3339();
        let writer = fixture.root.join("results/fault-wrong-read.jsonl");
        fs::write(
            &writer,
            format!(
                "{}\n",
                json!({"at":at,"stage":"ack","count":7,"latency_ms":1.0})
            ),
        )
        .unwrap();
        fs::write(
            fixture.root.join("results/reads-wrong-read.jsonl"),
            format!("{}\n", json!({"at":at,"outcome":"wrong","latency_ms":2.5})),
        )
        .unwrap();
        let before = records::digest(&writer).unwrap();
        let error = reporter
            .report(
                &fixture.lab,
                "wrong-read",
                &[json!({"phase":"after","at":at})],
            )
            .unwrap_err();
        assert!(error.to_string().contains("contract failure"), "{error}");
        let result =
            records::load(&fixture.root.join("results/wrong-read-observations.json")).unwrap();
        assert_eq!(result["phases"]["after"]["read_wrong"], 1);
        assert_eq!(result["phases"]["after"]["write_acked_rows"], 7);
        assert_eq!(before, records::digest(&writer).unwrap());
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn changed_phase_binary_refuses_without_rewriting_a_witness() {
        let fixture = crate::projected::Fixture::new().unwrap();
        fixture.install_phase_binary().unwrap();
        let reporter = Reporter::new(&fixture.root).unwrap();
        let witness = fixture.root.join("results/fault-changed.jsonl");
        fs::write(&witness, b"retained original witness\n").unwrap();
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&reporter.program)
            .unwrap()
            .write_all(b"changed fixture binary")
            .unwrap();
        let error = reporter.report(&fixture.lab, "changed", &[]).unwrap_err();
        assert!(error.to_string().contains("reporter changed"), "{error}");
        assert_eq!(fs::read(&witness).unwrap(), b"retained original witness\n");
        assert!(
            !fixture
                .root
                .join("results/changed-observations.json")
                .exists()
        );
        assert!(fixture.state()["calls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn actual_ack_barrier_refuses_empty_physical_state_before_point_reads() {
        let fixture = crate::projected::Fixture::new().unwrap();
        fixture.install_policy().unwrap();
        let policy = Policy::new(&fixture.root, &fixture.lab.runner).unwrap();
        let case = "empty-shards";
        let mut journal = String::new();
        for group in 0..3 {
            for stage in ["attempt", "ack"] {
                journal += &format!(
                    "{}\n",
                    json!({"stage":stage,"ids":[group],"count":1,"shard_key":format!("customers-{group}")})
                );
            }
        }
        fs::write(
            fixture.root.join(format!("results/fault-{case}.jsonl")),
            journal,
        )
        .unwrap();
        let mut state = fixture.state();
        let mut containers = Vec::new();
        for (index, host) in PEERS.iter().enumerate() {
            let mut row = fixture.container(host, &format!("{:064x}", index + 1));
            row["State"]["Running"] = json!(true);
            containers.push(row);
            state["api"][format!("{host}:GET:/collections/turbo4/cluster")] = json!({"peer_id":index+1,"local_shards":[],"remote_shards":[],"shard_transfers":[]});
        }
        state["containers"] = json!(containers);
        fixture.set(&state);
        let error = barrier(&fixture.lab, &policy, case).unwrap_err();
        assert!(
            error.to_string().contains("missing customer shard"),
            "{error}"
        );
        let state = fixture.state();
        let calls: Vec<_> = state["calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|call| call[0] == "exec")
            .collect();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|call| call[5] == "GET"));
    }
}
