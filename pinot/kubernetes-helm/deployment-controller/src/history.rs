//! Typed, streaming durable source history independent of Pinot query counters.
use crate::{Result, cluster::Lab, source, state, tasks};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Fixture {
    pub run: String,
    pub rows: u64,
    pub table: String,
    pub topic: String,
    pub time_ms: i64,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, Debug)]
pub struct Event {
    pub order_id: i64,
    pub customer_id: i64,
    pub version: i64,
    pub cents: i64,
    pub status: String,
    pub body: String,
    pub time_ms: i64,
}
#[derive(Deserialize)]
struct Record {
    outcome: String,
    events: Vec<Event>,
    #[serde(default)]
    at_ns: u64,
}
pub struct Witness {
    fixture: Fixture,
    acknowledged_events: u64,
    invoked_events: u64,
    journal_sha256: String,
}
pub fn valid_run(run: &str) -> Result<()> {
    if run.is_empty() || !run.bytes().all(|v| v.is_ascii_digit()) || run.parse::<u64>().is_err() {
        return Err("Invalid source run identity".into());
    }
    Ok(())
}
pub fn fixture(case: &Path) -> Result<Fixture> {
    let f: Fixture = state::read_json(&case.join("fixture.json"))?;
    valid_run(&f.run)?;
    if case.file_name().and_then(|n| n.to_str()) != Some(&f.run)
        || !(1..=1000000).contains(&f.rows)
        || f.table != format!("deliveries_{}", f.run)
        || f.topic != format!("deliveries-{}", f.run)
    {
        return Err("Fixture identity/domain differs from declared source corpus".into());
    }
    Ok(f)
}
fn expected_event(f: &Fixture, id: i64, version: i64) -> Result<Event> {
    if id < 0 || id as u64 >= f.rows || !(1..=3).contains(&version) {
        return Err("Source event outside fixture domain".into());
    }
    let body = if id % 2 == 0 {
        "delivery-event-".repeat(18)
    } else {
        format!("{:x}", Sha256::digest(format!("seed=20261128;order={id}"))).repeat(4)
    };
    let status = match version {
        1 => "created",
        2 => "shipping",
        3 => "delivered",
        _ => unreachable!(),
    };
    Ok(Event {
        order_id: id,
        customer_id: id % 10000,
        version,
        cents: 1000 + id * 7,
        status: status.into(),
        body,
        time_ms: f.time_ms + version,
    })
}
fn journal_lines(path: &Path, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    state::regular(path)?;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut bounded = reader.by_ref().take(16 * 1024 * 1024 + 1);
        let n = bounded.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if line.len() > 16 * 1024 * 1024 || !line.ends_with(b"\n") {
            return Err("Stopped witness contains an oversized/incomplete record".into());
        }
        visit(&line)?;
    }
    Ok(())
}
pub fn lines(path: &Path, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    journal_lines(path, |line| visit(serde_json::from_slice(line)?))
}

pub fn inventory(case: &Path) -> Result<Witness> {
    let f = fixture(case)?;
    let mut invoked = 0u64;
    let mut acknowledged = 0u64;
    let mut pending = BTreeMap::<(i64, i64), u8>::new();
    // Every event body is checked as it is read. Only the version counts and
    // the outstanding invocation need to survive between records.
    let mut counts = vec![[0u8; 3]; f.rows as usize];
    let mut digest = Sha256::new();
    journal_lines(&case.join("producer.jsonl"), |line| {
        digest.update(line);
        let row: Record = serde_json::from_slice(line)?;
        if row.outcome == "invoked" {
            if !pending.is_empty() {
                return Err("New producer invocation before prior completion".into());
            }
            if row.events.is_empty() || row.events.len() > 8192 {
                return Err("Empty/oversized producer batch".into());
            }
            for event in &row.events {
                if *event != expected_event(&f, event.order_id, event.version)? {
                    return Err("Source event differs from deterministic seven-field corpus".into());
                }
            }
            invoked += row.events.len() as u64;
            for e in row.events {
                let n = pending.entry((e.order_id, e.version)).or_default();
                *n = n
                    .checked_add(1)
                    .ok_or("Invoked duplicate multiplicity overflow")?;
            }
        } else if row.outcome == "ack" {
            if row.events.is_empty() {
                return Err("Empty ACK batch".into());
            }
            for event in row.events {
                if event != expected_event(&f, event.order_id, event.version)? {
                    return Err("ACK event differs from deterministic source".into());
                }
                let key = (event.order_id, event.version);
                let n = pending
                    .get_mut(&key)
                    .ok_or("ACK lacks matching invocation/multiplicity")?;
                *n -= 1;
                if *n == 0 {
                    pending.remove(&key);
                }
                let count = &mut counts[event.order_id as usize][event.version as usize - 1];
                let expected = if event.version == 3 { 2 } else { 1 };
                if *count == expected {
                    return Err("Duplicate source event multiplicity".into());
                }
                *count += 1;
                acknowledged += 1;
            }
        } else if row.outcome == "ambiguous" {
            return Err("Ambiguous source publication remains unqualified".into());
        } else {
            return Err("Unknown producer outcome".into());
        }
        Ok(())
    })?;
    if !pending.is_empty() || acknowledged != f.rows * 4 || invoked != acknowledged {
        return Err("Full requested source corpus did not complete".into());
    }
    if counts.iter().any(|count| *count != [1, 1, 2]) {
        return Err("Missing/duplicate source version multiplicity".into());
    }
    Ok(Witness {
        fixture: f,
        acknowledged_events: acknowledged,
        invoked_events: invoked,
        journal_sha256: format!("{:x}", digest.finalize()),
    })
}
pub fn register(lab: &Lab, run: &str, kind: &str, rows: u64, batch: u64) -> Result<()> {
    valid_run(run)?;
    let owner = lab.owner(false)?;
    let path = lab.results.join("native-case-inventory.json");
    let mut index: Value = if path.exists() {
        state::read_json(&path)?
    } else {
        json!({"generation":owner["generation"],"cases":{}})
    };
    if index["generation"] != owner["generation"] || index["cases"].get(run).is_some() {
        return Err("Case inventory generation/identity collision".into());
    }
    index["cases"][run] = json!({"kind":kind,"rows":rows,"batch_entities":batch,"image":owner["image"],"source":source::controller_source(&lab.root)?,"inputs":owner["inputs"]});
    state::replace_file(&path, &serde_json::to_vec_pretty(&index)?)?;
    Ok(())
}
pub fn cases(results: &Path) -> Result<BTreeMap<String, Value>> {
    let index: Value = state::read_json(&results.join("native-case-inventory.json"))?;
    let owner: Value = state::read_json(&results.join("native-owner.json"))?;
    if index["generation"] != owner["generation"] {
        return Err("Source index belongs to another generation".into());
    }
    let map = index["cases"].as_object().ok_or("Expected source cases")?;
    if map.is_empty() {
        return Err("No expected source cases".into());
    }
    let root = results.join("native-state/cases");
    state::real_tree(&root, false)?;
    let actual = fs::read_dir(&root)?
        .map(|e| e.map(|v| v.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    if actual != map.keys().cloned().collect() {
        return Err("Actual case roots differ from durable expected inventory".into());
    }
    let mut found = BTreeMap::new();
    for (run, entry) in map {
        valid_run(run)?;
        let dir = root.join(run);
        state::real_tree(&dir, false)?;
        fixture(&dir)?;
        state::regular(&dir.join("producer.jsonl"))?;
        found.insert(run.clone(), entry.clone());
    }
    Ok(found)
}
fn seal_files(case: &Path) -> Result<Value> {
    let mut out = serde_json::Map::new();
    for name in [
        "fixture.json",
        "producer.jsonl",
        "producer-done.json",
        "live-reader.jsonl",
        "case-status.json",
        "controller-outcome.json",
    ] {
        out.insert(name.into(), state::hash_file(&case.join(name))?.into());
    }
    Ok(out.into())
}
pub fn seal_case(case: &Path) -> Result<()> {
    let mut seal = seal_files(case)?;
    seal["verification_sha256"] = json!(verification_files(case, fixture(case)?.rows)?);
    state::write_json_once(&case.join("source-seal.json"), &seal)
}
pub fn validate_case(case: &Path) -> Result<Value> {
    validate_case_with_witness(case, &inventory(case)?)
}

pub fn validate_case_with_witness(case: &Path, witness: &Witness) -> Result<Value> {
    let evidence = case_evidence(case, witness)?;
    Ok(
        json!({"passed":true,"entities":evidence.rows,"acknowledged_events":witness.acknowledged_events,"invoked_events":witness.invoked_events,"ambiguous_events":0,"producer_journal_sha256":witness.journal_sha256}),
    )
}

#[derive(PartialEq, Eq, Serialize)]
struct CaseEvidence {
    rows: u64,
    source: Value,
    sealed_verifications: Option<BTreeMap<String, String>>,
    verifications: BTreeMap<String, String>,
}

fn case_evidence(case: &Path, witness: &Witness) -> Result<CaseEvidence> {
    let f = fixture(case)?;
    if f != witness.fixture {
        return Err("Fixture changed since source witness replay".into());
    }
    let done: Value = state::read_json(&case.join("producer-done.json"))?;
    let status: Value = state::read_json(&case.join("case-status.json"))?;
    let outcome: Value = state::read_json(&case.join("controller-outcome.json"))?;
    if status["passed"] != true
        || outcome["action_passed"] != true
        || done["acknowledged_events"] != witness.acknowledged_events
        || done["entities"] != f.rows
    {
        return Err("Case/native producer completion failed".into());
    }
    let mut seal: Value = state::read_json(&case.join("source-seal.json"))?;
    let sealed_verifications: Option<BTreeMap<String, String>> = seal
        .as_object_mut()
        .ok_or("Source seal object")?
        .remove("verification_sha256")
        .map(serde_json::from_value)
        .transpose()?;
    if seal["producer.jsonl"] != witness.journal_sha256 || seal != seal_files(case)? {
        return Err("Source witnesses changed after completion".into());
    }
    let verifications = verification_files(case, f.rows)?;
    if let Some(initial) = &sealed_verifications
        && (initial.is_empty() || !includes(&verifications, initial))
    {
        return Err("Sealed verification captures changed after completion".into());
    }
    Ok(CaseEvidence {
        rows: f.rows,
        source: seal,
        sealed_verifications,
        verifications,
    })
}

fn includes(actual: &BTreeMap<String, String>, expected: &BTreeMap<String, String>) -> bool {
    expected
        .iter()
        .all(|(name, hash)| actual.get(name) == Some(hash))
}

fn verification_files(case: &Path, rows: u64) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(case)? {
        let p = entry?.path();
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("UTF8 case file")?;
        if name.starts_with("verify-") && name.ends_with(".json") {
            state::regular(&p)?;
            const MAX_CAPTURE_BYTES: u64 = 64 * 1024;
            let mut bytes = Vec::new();
            fs::File::open(&p)?
                .take(MAX_CAPTURE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_CAPTURE_BYTES {
                return Err("Oversized native verification capture".into());
            }
            let proof: Value = serde_json::from_slice(&bytes)?;
            if proof["passed"] != true
                || proof["entities"] != rows
                || proof["stored"] != rows
                || proof["missing"] != 0
                || proof["mismatch"] != 0
            {
                return Err("Native verification capture disagrees with independent corpus".into());
            }
            files.insert(name.to_owned(), format!("{:x}", Sha256::digest(bytes)));
        }
    }
    if files.is_empty() {
        return Err("No native full-body verification capture".into());
    }
    Ok(files)
}

const VERIFICATION_PROOF_PREFIX: &str = "readback-v1:";

#[derive(PartialEq, Eq, Serialize)]
struct ProofEvidence {
    cases: BTreeMap<String, CaseEvidence>,
    case_inventory: String,
}

fn proof_evidence(results: &Path) -> Result<ProofEvidence> {
    let mut evidence = BTreeMap::new();
    for (run, _) in cases(results)? {
        let case = results.join("native-state/cases").join(&run);
        evidence.insert(run, case_evidence(&case, &inventory(&case)?)?);
    }
    Ok(ProofEvidence {
        cases: evidence,
        case_inventory: state::hash_file(&results.join("native-case-inventory.json"))?,
    })
}

impl ProofEvidence {
    fn proof(&self) -> Result<String> {
        Ok(format!(
            "{VERIFICATION_PROOF_PREFIX}{:x}",
            Sha256::digest(serde_json::to_vec(self)?)
        ))
    }

    fn legacy_proof(&self) -> Result<String> {
        let mut map = serde_json::Map::new();
        for (run, case) in &self.cases {
            if case.sealed_verifications.is_some() {
                return Err(
                    "Legacy teardown proof cannot authorize a verification-bound case".into(),
                );
            }
            map.insert(run.clone(), case.source.clone());
        }
        map.insert("case_inventory".into(), self.case_inventory.clone().into());
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&map)?)))
    }
}

pub fn check_proof(results: &Path, expected: &str) -> Result<()> {
    let evidence = proof_evidence(results)?;
    let actual = if expected.starts_with(VERIFICATION_PROOF_PREFIX) {
        evidence.proof()?
    } else {
        evidence.legacy_proof()?
    };
    if actual != expected {
        return Err(
            "Source cases/inventory or verification captures changed after teardown authorization"
                .into(),
        );
    }
    Ok(())
}

pub fn verify_all(lab: &Lab) -> Result<String> {
    let mut expected = proof_evidence(&lab.results)?;
    for (run, evidence) in &mut expected.cases {
        let case = lab.results.join("native-state/cases").join(run);
        tasks::workload(lab, &["verify", run])?;
        let readbacks = verification_files(&case, evidence.rows)?;
        if readbacks.len() != evidence.verifications.len() + 1
            || !includes(&readbacks, &evidence.verifications)
        {
            return Err(
                "Full readback must add one native capture and preserve earlier captures".into(),
            );
        }
        fs::File::open(&case)?.sync_all()?;
        evidence.verifications = readbacks;
    }
    if proof_evidence(&lab.results)? != expected {
        return Err("Source or verification captures changed during full readback".into());
    }
    expected.proof()
}

#[cfg(test)]
pub(crate) fn proof(results: &Path) -> Result<String> {
    proof_evidence(results)?.proof()
}
pub fn outage(journal: &Path, start: u64, end: u64) -> Result<Value> {
    let mut events = 0u64;
    let mut batches = 0u64;
    journal_lines(journal, |line| {
        let row: Record = serde_json::from_slice(line)?;
        if row.outcome == "ack" && start <= row.at_ns && row.at_ns < end {
            events += row.events.len() as u64;
            batches += 1;
        }
        Ok(())
    })?;
    if events == 0 {
        return Err("No durable ACK progress during actual worker outage".into());
    }
    Ok(
        json!({"outage_started_ns":start,"observed_before_return_ns":end,"acknowledged_batches":batches,"acknowledged_events":events}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_tail_is_not_a_stopped_witness() -> Result<()> {
        let root = state::test_directory("partial")?;
        fs::write(root.join("journal"), "{}")?;
        assert!(lines(&root.join("journal"), |_| Ok(())).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn completed_fixture(results: &Path, run: &str) -> Result<()> {
    let directory = results.join("native-state/cases").join(run);
    fs::create_dir_all(&directory)?;
    let f = Fixture {
        run: run.into(),
        rows: 1,
        table: format!("deliveries_{run}"),
        topic: format!("deliveries-{run}"),
        time_ms: 1000,
    };
    state::write_json_once(&directory.join("fixture.json"), &f)?;
    let events = [1, 3, 2, 3]
        .into_iter()
        .map(|version| expected_event(&f, 0, version))
        .collect::<Result<Vec<_>>>()?;
    let journal = format!(
        "{}\n{}\n",
        json!({"outcome":"invoked","at_ns":1,"events":events}),
        json!({"outcome":"ack","at_ns":2,"events":events})
    );
    fs::write(directory.join("producer.jsonl"), journal)?;
    for (name, value) in [
        (
            "producer-done.json",
            json!({"acknowledged_events":4,"entities":1}),
        ),
        ("case-status.json", json!({"passed":true})),
        ("controller-outcome.json", json!({"action_passed":true})),
        (
            "verify-1.json",
            json!({"passed":true,"entities":1,"stored":1,"missing":0,"mismatch":0}),
        ),
    ] {
        state::write_json_once(&directory.join(name), &value)?;
    }
    fs::write(directory.join("live-reader.jsonl"), b"{}\n")?;
    seal_case(&directory)?;
    state::write_json_once(
        &results.join("native-case-inventory.json"),
        &json!({"generation":"123-1-1","cases":{run:{"rows":1,"batch_entities":1}}}),
    )?;
    Ok(())
}

#[cfg(test)]
mod oracle_controls {
    use super::*;

    #[test]
    fn initial_verification_seal_rejects_replacements_and_missing_captures() -> Result<()> {
        let root = state::test_directory("initial-readback-seal")?;
        completed_fixture(&root, "100")?;
        let case = root.join("native-state/cases/100");
        let first = case.join("verify-1.json");
        let original = fs::read(&first)?;
        fs::write(case.join("verify-2.json"), &original)?;
        fs::write(&first, [original.as_slice(), b"\n"].concat())?;
        assert!(validate_case(&case).is_err());
        fs::remove_file(first)?;
        assert!(validate_case(&case).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn unprefixed_archive_proof_replays_with_the_original_receipt_shape() -> Result<()> {
        let root = state::test_directory("legacy-readback-seal")?;
        completed_fixture(&root, "100")?;
        state::write_json_once(
            &root.join("native-owner.json"),
            &json!({"generation":"123-1-1"}),
        )?;
        let case = root.join("native-state/cases/100");
        let original = seal_files(&case)?;
        let index = state::hash_file(&root.join("native-case-inventory.json"))?;
        let previous = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(
                &json!({"100": original,"case_inventory": index})
            )?)
        );
        assert!(check_proof(&root, &previous).is_err());
        let seal = case.join("source-seal.json");
        fs::write(&seal, serde_json::to_vec(&original)?)?;
        let bytes = fs::read(&seal)?;
        check_proof(&root, &previous)?;
        check_proof(&root, &proof(&root)?)?;
        assert_eq!(fs::read(&seal)?, bytes);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replayed_witness_cannot_validate_different_sealed_journal_bytes() -> Result<()> {
        let root = state::test_directory("stale-proof")?;
        completed_fixture(&root, "100")?;
        let case = root.join("native-state/cases/100");
        let witness = inventory(&case)?;
        assert_eq!(
            validate_case_with_witness(&case, &witness)?,
            validate_case(&case)?
        );

        let journal = case.join("producer.jsonl");
        let copy = fs::read_to_string(&journal)?;
        fs::write(&journal, format!(" {copy}"))?;
        fs::remove_file(case.join("source-seal.json"))?;
        seal_case(&case)?;
        assert!(validate_case(&case).is_ok());
        assert!(
            validate_case_with_witness(&case, &witness)
                .unwrap_err()
                .to_string()
                .contains("Source witnesses changed")
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replay_requires_each_versions_exact_multiplicity_even_when_totals_match() -> Result<()> {
        let root = state::test_directory("same-count-wrong-versions")?;
        completed_fixture(&root, "100")?;
        let case = root.join("native-state/cases/100");
        let f = fixture(&case)?;
        let events = [1, 1, 2, 3]
            .into_iter()
            .map(|version| expected_event(&f, 0, version))
            .collect::<Result<Vec<_>>>()?;
        fs::write(
            case.join("producer.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"outcome":"invoked","events":events}),
                json!({"outcome":"ack","events":events}),
            ),
        )?;
        assert!(
            inventory(&case)
                .err()
                .ok_or("Incorrect version totals passed")?
                .to_string()
                .contains("Duplicate source event multiplicity")
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn independent_corpus_rejects_wrong_fields_and_duplicate_version_domain() -> Result<()> {
        for field in ["body", "version", "time_ms"] {
            let root = state::test_directory("source-oracle")?;
            completed_fixture(&root, "100")?;
            let case = root.join("native-state/cases/100");
            let mut rows = Vec::new();
            lines(&case.join("producer.jsonl"), |value| {
                rows.push(value);
                Ok(())
            })?;
            for row in &mut rows {
                row["events"][0][field] = if field == "body" {
                    json!("wrong")
                } else {
                    json!(999)
                };
            }
            fs::write(
                case.join("producer.jsonl"),
                format!("{}\n{}\n", rows[0], rows[1]),
            )?;
            assert!(inventory(&case).is_err());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
    #[test]
    fn expected_case_inventory_detects_deleted_whole_case_and_alias_root() -> Result<()> {
        for linked in [true, false] {
            let root = state::test_directory("expected-case")?;
            completed_fixture(&root, "100")?;
            state::write_json_once(
                &root.join("native-owner.json"),
                &json!({"generation":"123-1-1"}),
            )?;
            let case = root.join("native-state/cases/100");
            if linked {
                let other = root.join("retained");
                fs::rename(&case, &other)?;
                std::os::unix::fs::symlink(&other, &case)?;
            } else {
                fs::remove_dir_all(&case)?;
            }
            assert!(cases(&root).is_err());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
    #[test]
    fn outage_ack_window_excludes_previous_and_later_batches() -> Result<()> {
        let root = state::test_directory("ack-window")?;
        let path = root.join("journal");
        let line = |time| {
            format!(
                "{}\n",
                json!({"outcome":"ack","at_ns":time,"events":[{"order_id":0,"customer_id":0,"version":1,"cents":1000,"status":"created","body":"any","time_ms":1}]})
            )
        };
        fs::write(&path, format!("{}{}{}", line(9), line(10), line(20)))?;
        assert_eq!(outage(&path, 10, 20)?["acknowledged_events"], 1);
        assert!(outage(&path, 11, 20).is_err());
        fs::write(&path, format!("{}{{", line(10)))?;
        assert!(outage(&path, 10, 20).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
