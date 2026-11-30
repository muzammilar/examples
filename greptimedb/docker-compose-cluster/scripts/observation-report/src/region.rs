//! Verify native region ownership before and after operator-driven peer changes.

use super::{Result, operator};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

#[derive(Deserialize)]
struct PeerPlan {
    original: Vec<u64>,
    added: Vec<u64>,
}

fn peer_set(peers: &[u64]) -> Result<BTreeSet<u64>> {
    let count = peers.len();
    let set: BTreeSet<_> = peers.iter().copied().collect();
    if set.len() != count {
        return Err("duplicate native peer ID".into());
    }
    Ok(set)
}

impl PeerPlan {
    fn rosters(self) -> Result<(BTreeSet<u64>, BTreeSet<u64>)> {
        let original = peer_set(&self.original)?;
        let added = peer_set(&self.added)?;
        if original.len() != 3 || added.len() != 2 || !original.is_disjoint(&added) {
            return Err(
                "scale plan must identify three original and two distinct added peers".into(),
            );
        }
        Ok((original, added))
    }
}

#[derive(Deserialize)]
struct Region(String, u64, u64, String);

fn ownership(rows: Vec<Region>, members: &BTreeSet<u64>) -> Result<BTreeMap<u64, (String, u64)>> {
    let mut regions = BTreeMap::new();
    for Region(table, id, owner, state) in rows {
        if table.is_empty() || state != "ALIVE" || !members.contains(&owner) {
            return Err(format!("region {id} has unavailable or foreign owner {owner}").into());
        }
        if regions.insert(id, (table, owner)).is_some() {
            return Err(format!("duplicate region ID {id}").into());
        }
    }
    if regions.is_empty() {
        return Err("native region query returned no regions".into());
    }
    Ok(regions)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Out,
    In,
}

#[derive(Deserialize)]
struct Migration {
    direction: Direction,
    peers: PeerPlan,
    current: Vec<u64>,
    regions: Vec<Region>,
}

fn migration(input: Migration) -> Result<Value> {
    let (original, added) = input.peers.rosters()?;
    let all: BTreeSet<_> = original.union(&added).copied().collect();
    if peer_set(&input.current)? != all || peer_set(&input.current[..3])? != original {
        return Err("active native peers differ from the saved scale plan".into());
    }
    let mut regions = ownership(input.regions, &all)?;
    let originals: Vec<_> = original.iter().copied().collect();
    let workload: Vec<_> = regions
        .iter()
        .filter_map(|(&id, (table, _))| (table == "fleet_load").then_some(id))
        .collect();
    if workload.len() != 3 {
        return Err("expected three native fleet_load regions".into());
    }
    let moves: Vec<_> = match input.direction {
        Direction::Out => {
            if regions.values().any(|(_, peer)| !original.contains(peer)) {
                return Err("an added peer already owns a region before migration".into());
            }
            workload
                .into_iter()
                .zip(added)
                .map(|(id, target)| (id, regions[&id].1, target))
                .collect()
        }
        Direction::In => regions
            .iter()
            .filter(|(_, (_, peer))| added.contains(peer))
            .map(|(&id, (_, source))| (id, *source, originals[(id % 3) as usize]))
            .collect(),
    };
    for &(id, _, target) in &moves {
        regions.get_mut(&id).expect("planned region exists").1 = target;
    }
    let expected: Vec<_> = regions
        .into_iter()
        .map(|(id, (table, peer))| json!([table, id, peer, "ALIVE"]))
        .collect();
    Ok(json!({"moves": moves, "expected_regions": expected}))
}

#[derive(Deserialize)]
struct Completed {
    peers: Vec<u64>,
    expected: Vec<Region>,
    observed: Vec<Region>,
}

#[derive(Deserialize)]
struct Registrations {
    pods: Vec<Value>,
    peers: Vec<(u64, String)>,
}

fn registered_peers(input: Registrations) -> Result<Option<Vec<u64>>> {
    let Some(ready) = operator::datanode_addresses(input.pods)? else {
        return Ok(None);
    };
    let addresses: BTreeSet<_> = ready.iter().copied().collect();
    if addresses.len() != ready.len() {
        return Err("multiple ready datanode pods advertise the same address".into());
    }
    let mut registrations = BTreeMap::new();
    for (id, address) in input.peers {
        if let Ok(address) = address.parse::<SocketAddr>()
            && addresses.contains(&address.ip())
            && registrations.insert(address.ip(), id).is_some()
        {
            return Err("multiple peer registrations for one ready datanode address".into());
        }
    }
    let roster = ready
        .iter()
        .map(|ip| registrations.get(ip).copied())
        .collect::<Option<Vec<_>>>();
    if let Some(ids) = &roster {
        peer_set(ids)?;
    }
    Ok(roster)
}

pub fn evaluate(mode: &str, input: Value) -> Result<Value> {
    match mode {
        "peers" => Ok(json!(registered_peers(serde_json::from_value(input)?)?)),
        "added" => {
            #[derive(Deserialize)]
            struct Snapshot {
                original: Vec<u64>,
                current: Vec<u64>,
            }
            let snapshot: Snapshot = serde_json::from_value(input)?;
            let original = peer_set(&snapshot.original)?;
            let current = peer_set(&snapshot.current)?;
            if original.len() != 3 {
                return Err("expected three original native peers".into());
            }
            if current.len() == 5 && snapshot.current[..3] == snapshot.original {
                Ok(json!(current.difference(&original).collect::<Vec<_>>()))
            } else {
                Ok(Value::Null)
            }
        }
        "plan" => migration(serde_json::from_value(input)?),
        "complete" => {
            let input: Completed = serde_json::from_value(input)?;
            let peers = peer_set(&input.peers)?;
            let expected = ownership(input.expected, &peers)?;
            let observed = ownership(input.observed, &peers)?;
            if expected != observed {
                return Err("native region ownership differs from the migration plan".into());
            }
            Ok(json!({"verified_regions": observed.len()}))
        }
        _ => Err(format!("unknown region state mode {mode}").into()),
    }
}
