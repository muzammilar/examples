//! Match each etcd endpoint's current status to its native HashKV reply.

use super::invalid;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

const ENDPOINTS: [&str; 3] = [
    "http://etcd0:2379",
    "http://etcd1:2379",
    "http://etcd2:2379",
];

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
struct Header {
    revision: u64,
    member_id: u64,
    cluster_id: u64,
    raft_term: u64,
}

#[derive(Deserialize)]
struct Status {
    header: Header,
}

#[derive(Deserialize)]
struct HashKv {
    header: Header,
    hash: u32,
    hash_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatusReply {
    endpoint: String,
    status: Status,
}

#[derive(Deserialize)]
struct HashReply {
    #[serde(rename = "Endpoint")]
    endpoint: String,
    #[serde(rename = "HashKV")]
    hash_kv: HashKv,
}

fn roster(
    rows: impl IntoIterator<Item = (String, Header)>,
) -> io::Result<BTreeMap<String, Header>> {
    let mut members = BTreeSet::new();
    let mut endpoints = BTreeMap::new();
    for (endpoint, header) in rows {
        if !ENDPOINTS.contains(&endpoint.as_str())
            || header.member_id == 0
            || !members.insert(header.member_id)
            || endpoints.insert(endpoint, header).is_some()
        {
            return Err(invalid("unexpected or duplicate etcd endpoint/member"));
        }
    }
    if endpoints.len() != ENDPOINTS.len() {
        return Err(invalid("expected all three etcd metadata endpoints"));
    }
    let current = endpoints[ENDPOINTS[0]];
    if current.cluster_id == 0
        || current.revision == 0
        || endpoints.values().any(|h| {
            h.cluster_id != current.cluster_id
                || h.raft_term != current.raft_term
                || h.revision != current.revision
        })
    {
        return Err(invalid("etcd members disagree on current metadata state"));
    }
    Ok(endpoints)
}

fn statuses(status: Value) -> io::Result<BTreeMap<String, Header>> {
    let rows: Vec<StatusReply> = serde_json::from_value(status).map_err(io::Error::other)?;
    roster(
        rows.into_iter()
            .map(|row| (row.endpoint, row.status.header)),
    )
}

pub fn revision(status: Value) -> io::Result<Value> {
    Ok(json!(statuses(status)?[ENDPOINTS[0]].revision))
}

pub fn proof(request: Value) -> io::Result<Value> {
    let status = request["status"].clone();
    let current = statuses(status.clone())?;
    let revision = current[ENDPOINTS[0]].revision;
    let native = request["native"].clone();
    let replies: Vec<HashReply> =
        serde_json::from_value(native.clone()).map_err(io::Error::other)?;
    let seen = roster(
        replies
            .iter()
            .map(|row| (row.endpoint.clone(), row.hash_kv.header)),
    )?;
    if current != seen
        || replies
            .iter()
            .any(|row| row.hash_kv.hash_revision != revision)
    {
        return Err(invalid(
            "matching historical hashes do not prove current metadata convergence",
        ));
    }
    let expected_hash = replies[0].hash_kv.hash;
    if replies
        .iter()
        .any(|reply| reply.hash_kv.hash != expected_hash)
    {
        return Err(invalid("etcd replicas differ at the same revision"));
    }
    Ok(json!({
        "revision": revision,
        "members": ENDPOINTS.len(),
        "matching_hashes": true,
        "current_revision_on_all_members": true,
        "status": status,
        "native": native,
    }))
}
