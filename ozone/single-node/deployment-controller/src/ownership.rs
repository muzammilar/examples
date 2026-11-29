use crate::{
    Result,
    command::{Engine, successful},
    state,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Inventory {
    pub containers: BTreeMap<String, String>,
    pub volumes: BTreeMap<String, Value>,
    pub networks: BTreeMap<String, Value>,
}

impl Inventory {
    pub async fn capture(engine: &Engine, containers: BTreeMap<String, String>) -> Result<Self> {
        crate::checks::owned_roles(&containers)?;
        let mut volumes = BTreeMap::new();
        for role in ["scm", "om", "datanode", "gateway"] {
            let name = format!("{}_{role}", engine.project);
            let value = inspect(engine, "volume", &name).await?;
            if value["Labels"]["com.docker.compose.project"] != engine.project
                || value["Labels"]["com.docker.compose.volume"] != role
                || value["CreatedAt"].as_str().is_none_or(str::is_empty)
            {
                return Err(format!(
                    "Volume {name} does not have exact example ownership and creation identity"
                )
                .into());
            }
            volumes.insert(name, volume_identity(&value));
        }
        let name = format!("{}_lab", engine.project);
        let network = inspect(engine, "network", &name).await?;
        if network["Labels"]["com.docker.compose.project"] != engine.project
            || network["Labels"]["com.docker.compose.network"] != "lab"
            || network["Id"].as_str().is_none_or(str::is_empty)
        {
            return Err("Network does not have exact example ownership".into());
        }
        let networks = BTreeMap::from([(name, network_identity(&network))]);
        let inventory = Self {
            containers,
            volumes,
            networks,
        };
        inventory.verify(engine, false).await?;
        Ok(inventory)
    }

    pub async fn verify(&self, engine: &Engine, allow_missing: bool) -> Result<()> {
        let actual = project_ids(engine, "container").await?;
        let expected = self.containers.values().cloned().collect();
        compare_members(&expected, &actual, allow_missing, "containers")?;
        // Inspect by immutable ID too: removing a Compose label cannot make an
        // owned container disappear from the teardown proof.
        let all = successful(
            engine
                .docker(
                    &["container", "ls", "--all", "--no-trunc", "--quiet"],
                    Duration::from_secs(30),
                )
                .await?,
            "list container identities",
        )?;
        for id in self
            .containers
            .values()
            .filter(|id| all.lines().any(|line| line == *id))
        {
            if !actual.contains(id) {
                return Err("Owned container lost its project label".into());
            }
        }
        for (kind, expected) in [("volume", &self.volumes), ("network", &self.networks)] {
            let members = project_ids(engine, kind).await?;
            let wanted = expected.keys().cloned().collect();
            compare_members(&wanted, &members, allow_missing, kind)?;
            // Also check names globally: an unlabelled replacement must never be
            // mistaken for a removed owned volume/network.
            let present = successful(
                engine
                    .docker(
                        &[kind, "ls", "--format", "{{.Name}}"],
                        Duration::from_secs(30),
                    )
                    .await?,
                "list owned resource names",
            )?;
            for (name, identity) in expected {
                if present.lines().any(|line| line == name) {
                    let value = inspect(engine, kind, name).await?;
                    let observed = if kind == "volume" {
                        volume_identity(&value)
                    } else {
                        network_identity(&value)
                    };
                    if &observed != identity {
                        return Err(format!("Owned {kind} {name} was replaced or changed").into());
                    }
                } else if !allow_missing {
                    return Err(format!("Owned {kind} {name} is missing").into());
                }
            }
        }
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Self> {
        state::read_json(path)
    }
}

pub async fn project_ids(engine: &Engine, kind: &str) -> Result<BTreeSet<String>> {
    let filter = format!("label=com.docker.compose.project={}", engine.project);
    let format = if kind == "container" {
        "{{.ID}}"
    } else {
        "{{.Name}}"
    };
    let mut args = vec![kind, "ls", "--filter", &filter, "--format", format];
    if kind == "container" {
        args.extend(["--all", "--no-trunc"]);
    }
    Ok(successful(
        engine.docker(&args, Duration::from_secs(30)).await?,
        "list example resources",
    )?
    .lines()
    .map(str::to_owned)
    .collect())
}

async fn inspect(engine: &Engine, kind: &str, name: &str) -> Result<Value> {
    let values: Vec<Value> = serde_json::from_str(&successful(
        engine
            .docker(&[kind, "inspect", name], Duration::from_secs(30))
            .await?,
        "inspect owned resource",
    )?)?;
    if values.len() != 1 {
        return Err("Expected one owned resource identity".into());
    }
    Ok(values.into_iter().next().ok_or("Missing owned identity")?)
}

fn volume_identity(value: &Value) -> Value {
    json!({"Name":value["Name"],"CreatedAt":value["CreatedAt"],"Driver":value["Driver"],"Mountpoint":value["Mountpoint"],"Labels":value["Labels"],"Options":value["Options"]})
}
fn network_identity(value: &Value) -> Value {
    json!({"Name":value["Name"],"Id":value["Id"],"Created":value["Created"],"Driver":value["Driver"],"Internal":value["Internal"],"Labels":value["Labels"],"IPAM":value["IPAM"]})
}
fn compare_members(
    expected: &BTreeSet<String>,
    actual: &BTreeSet<String>,
    missing: bool,
    kind: &str,
) -> Result<()> {
    if !actual.is_subset(expected) || (!missing && actual != expected) {
        return Err(
            format!("Unknown, replaced or missing {kind}; do not adopt project resources").into(),
        );
    }
    Ok(())
}

pub async fn reject_collisions(engine: &Engine) -> Result<()> {
    for kind in ["container", "volume", "network"] {
        if !project_ids(engine, kind).await?.is_empty() {
            return Err(format!("Unreceipted project {kind} exists").into());
        }
    }
    for (kind, names) in [
        ("volume", vec!["scm", "om", "datanode", "gateway"]),
        ("network", vec!["lab"]),
    ] {
        let all = successful(
            engine
                .docker(
                    &[kind, "ls", "--format", "{{.Name}}"],
                    Duration::from_secs(30),
                )
                .await?,
            "check resource name collisions",
        )?;
        if names.iter().any(|role| {
            all.lines()
                .any(|name| name == format!("{}_{role}", engine.project))
        }) {
            return Err("An existing resource collides with an example-owned name".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_accepts_only_exact_surviving_subsets() -> Result<()> {
        let expected = BTreeSet::from(["a".into(), "b".into()]);
        compare_members(&expected, &expected, false, "fixture")?;
        compare_members(&expected, &BTreeSet::from(["a".into()]), true, "fixture")?;
        assert!(
            compare_members(&expected, &BTreeSet::from(["a".into()]), false, "fixture").is_err()
        );
        assert!(
            compare_members(
                &expected,
                &BTreeSet::from(["foreign".into()]),
                true,
                "fixture"
            )
            .is_err()
        );
        let original = json!({"Name":"same","CreatedAt":"old","Labels":{}});
        let replacement = json!({"Name":"same","CreatedAt":"new","Labels":{}});
        assert_ne!(volume_identity(&original), volume_identity(&replacement));
        Ok(())
    }
}
