use crate::{Result, command::ROLES};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
pub struct Fixture {
    pub run: String,
    pub objects: u64,
    pub payload_bytes: u64,
}

#[derive(Deserialize)]
pub struct WriterDone {
    pub attempted: u64,
    pub acknowledged: u64,
    pub ambiguous: u64,
}

#[derive(Deserialize)]
pub struct Readback {
    pub passed: bool,
    pub acknowledged: u64,
    pub acknowledged_bytes: u64,
    pub listed: u64,
    pub missing: u64,
    pub mismatch: u64,
    pub ambiguous_present: u64,
}

pub fn run_name(name: &str) -> Result<()> {
    let digits = name.strip_prefix("run-").ok_or("Invalid run identifier")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Invalid run identifier".into());
    }
    Ok(())
}

pub fn complete_writer(name: &str, fixture: &Fixture, done: &WriterDone) -> Result<()> {
    run_name(name)?;
    if fixture.run != name || fixture.objects != 10 || fixture.payload_bytes != 1024 {
        return Err("Corpus differs from the declared ten-object minimal example".into());
    }
    if done.attempted != 10 || done.acknowledged != 10 || done.ambiguous != 0 {
        return Err(
            "Writer did not complete the declared corpus; preserve partial/ambiguous effects"
                .into(),
        );
    }
    Ok(())
}

pub fn exact_readback(observed: &Readback) -> Result<()> {
    if !observed.passed
        || observed.acknowledged != 10
        || observed.listed != 10
        || observed.acknowledged_bytes != 10 * 1024
        || observed.missing != 0
        || observed.mismatch != 0
        || observed.ambiguous_present != 0
    {
        return Err("Full minimal corpus did not pass independent exact-body readback".into());
    }
    Ok(())
}

pub fn owned_roles(roles: &BTreeMap<String, String>) -> Result<()> {
    let expected = ROLES.into_iter().collect::<BTreeSet<_>>();
    let actual = roles.keys().map(String::as_str).collect::<BTreeSet<_>>();
    if actual != expected
        || roles.values().any(String::is_empty)
        || roles.values().collect::<BTreeSet<_>>().len() != ROLES.len()
    {
        return Err("Expected exactly five distinct owned container identities".into());
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Bucket {
    #[serde(rename = "bucketLayout")]
    layout: String,
    #[serde(rename = "replicationConfig")]
    replication: Replication,
}

#[derive(Deserialize)]
struct Replication {
    #[serde(rename = "replicationType")]
    kind: String,
    #[serde(rename = "replicationFactor")]
    factor: String,
}

pub fn bucket(bucket: &Bucket) -> Result<()> {
    if bucket.layout != "OBJECT_STORE"
        || bucket.replication.kind != "RATIS"
        || bucket.replication.factor != "ONE"
    {
        return Err("Minimal bucket differs from declared OBJECT_STORE/RATIS/ONE".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_or_ambiguous_publication_cannot_qualify_the_full_corpus() -> Result<()> {
        let fixture: Fixture =
            serde_json::from_str(r#"{"run":"run-1","objects":10,"payload_bytes":1024}"#)?;
        for body in [
            r#"{"attempted":1,"acknowledged":1,"ambiguous":0}"#,
            r#"{"attempted":10,"acknowledged":9,"ambiguous":0}"#,
            r#"{"attempted":10,"acknowledged":10,"ambiguous":1}"#,
        ] {
            assert!(complete_writer("run-1", &fixture, &serde_json::from_str(body)?).is_err());
        }
        complete_writer(
            "run-1",
            &fixture,
            &WriterDone {
                attempted: 10,
                acknowledged: 10,
                ambiguous: 0,
            },
        )?;
        assert!(
            complete_writer(
                "run-2",
                &fixture,
                &WriterDone {
                    attempted: 10,
                    acknowledged: 10,
                    ambiguous: 0
                }
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn summary_success_does_not_hide_missing_wrong_or_extra_objects() -> Result<()> {
        let valid = serde_json::json!({"passed":true,"acknowledged":10,"acknowledged_bytes":10240,"listed":10,"missing":0,"mismatch":0,"ambiguous_present":0});
        exact_readback(&serde_json::from_value(valid.clone())?)?;
        for (field, value) in [
            ("listed", 11),
            ("acknowledged", 9),
            ("acknowledged_bytes", 9),
            ("missing", 1),
            ("mismatch", 1),
            ("ambiguous_present", 1),
        ] {
            let mut changed = valid.clone();
            changed[field] = value.into();
            assert!(
                exact_readback(&serde_json::from_value(changed)?).is_err(),
                "accepted {field}"
            );
        }
        Ok(())
    }

    #[test]
    fn absent_duplicate_and_foreign_role_receipts_are_rejected() -> Result<()> {
        let mut roles = ROLES
            .into_iter()
            .map(|role| (role.to_owned(), format!("id-{role}")))
            .collect::<BTreeMap<_, _>>();
        owned_roles(&roles)?;
        roles.insert("gateway".into(), "id-scm".into());
        assert!(owned_roles(&roles).is_err());
        roles.remove("gateway");
        assert!(owned_roles(&roles).is_err());
        roles.insert("foreign".into(), "id-foreign".into());
        assert!(owned_roles(&roles).is_err());
        for name in ["run-", "../run-1", "run-1/../2", "run-abc"] {
            assert!(run_name(name).is_err());
        }
        Ok(())
    }
}
