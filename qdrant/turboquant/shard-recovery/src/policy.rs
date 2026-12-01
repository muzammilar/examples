use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const HOSTS: [&str; 3] = ["q0", "q1", "q2"];
const COLLECTIONS: [&str; 4] = ["float-ram", "float-disk", "scalar8", "turbo4"];
const GROUPS: [&str; 3] = ["customers-0", "customers-1", "customers-2"];
type Result<T> = std::result::Result<T, String>;
fn require(ok: bool, message: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(message.into()) }
}
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}
#[derive(Deserialize)]
struct Peer {
    uri: String,
}
#[derive(Deserialize)]
struct Raft {
    leader: Option<u64>,
}
#[derive(Deserialize)]
struct Graph {
    peer_id: u64,
    peers: BTreeMap<String, Peer>,
    raft_info: Raft,
}
impl Graph {
    fn peers(&self) -> Result<BTreeMap<String, u64>> {
        let mut result = BTreeMap::new();
        for (id, peer) in &self.peers {
            let number: u64 = id.parse().map_err(|_| "invalid peer ID")?;
            require(
                number != 0 && number.to_string() == *id,
                "noncanonical peer ID",
            )?;
            let host = HOSTS
                .iter()
                .find(|host| {
                    peer.uri == format!("http://{host}:6335")
                        || peer.uri == format!("http://{host}:6335/")
                })
                .ok_or("foreign peer URI")?;
            require(
                result.insert((*host).to_owned(), number).is_none(),
                "duplicate peer host",
            )?;
        }
        require(
            self.peer_id != 0 && self.peers.contains_key(&self.peer_id.to_string()),
            "missing reporting peer",
        )?;
        if let Some(leader) = self.raft_info.leader {
            require(
                self.peers.contains_key(&leader.to_string()),
                "foreign leader",
            )?;
        }
        Ok(result)
    }
}
#[derive(Deserialize)]
struct Shard {
    shard_id: u32,
    shard_key: String,
    state: String,
}
#[derive(Deserialize)]
struct Remote {
    shard_id: u32,
    peer_id: u64,
}
#[derive(Deserialize)]
struct Cluster {
    peer_id: u64,
    local_shards: Vec<Shard>,
    remote_shards: Vec<Remote>,
    shard_transfers: Vec<Value>,
}
impl Cluster {
    fn local(&self, complete: bool) -> Result<BTreeMap<String, u32>> {
        let mut result = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for shard in &self.local_shards {
            require(
                GROUPS.contains(&shard.shard_key.as_str()) && shard.shard_id != 0,
                "foreign local shard",
            )?;
            require(
                ids.insert(shard.shard_id)
                    && result
                        .insert(shard.shard_key.clone(), shard.shard_id)
                        .is_none(),
                "duplicate local shard",
            )?;
        }
        require(!complete || result.len() == 3, "missing customer shard")?;
        Ok(result)
    }
    fn active(&self) -> bool {
        self.shard_transfers.is_empty() && self.local_shards.iter().all(|s| s.state == "Active")
    }
}
#[derive(Deserialize)]
struct Ready {
    graphs: BTreeMap<String, Graph>,
    collections: BTreeMap<String, BTreeMap<String, Cluster>>,
}
fn roster<T>(map: &BTreeMap<String, T>, expected: &[&str]) -> Result<()> {
    require(
        map.len() == expected.len() && expected.iter().all(|s| map.contains_key(*s)),
        "incomplete or foreign response roster",
    )
}
fn ready(input: Ready) -> Result<Value> {
    roster(&input.graphs, &HOSTS)?;
    roster(&input.collections, &HOSTS)?;
    let peers = input.graphs["q0"].peers()?;
    if peers.len() != 3 {
        return Ok(json!(false));
    }
    let mut shard_ids: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for host in HOSTS {
        let graph = &input.graphs[host];
        if graph.peers()? != peers
            || graph.raft_info.leader.is_none()
            || graph.raft_info.leader != input.graphs["q0"].raft_info.leader
        {
            return Ok(json!(false));
        }
        require(
            graph.peer_id == peers[host],
            "reporting peer belongs to another host",
        )?;
        roster(&input.collections[host], &COLLECTIONS)?;
        for name in COLLECTIONS {
            let info = &input.collections[host][name];
            require(
                info.peer_id == peers[host],
                "collection peer identity changed",
            )?;
            let local = info.local(false)?;
            if local.len() != 3 || !info.active() {
                return Ok(json!(false));
            }
            if let Some(previous) = shard_ids.insert(name.into(), local.clone()) {
                require(previous == local, "replica shard identities disagree")?;
            }
        }
    }
    Ok(json!(true))
}
#[derive(Deserialize)]
struct Target {
    graph: Graph,
    mode: String,
    alternate: Option<String>,
}
fn target(input: Target) -> Result<Value> {
    let peers = input.graph.peers()?;
    roster(&peers, &HOSTS)?;
    let peer = match input.mode.as_str() {
        "process" => input.graph.raft_info.leader.ok_or("no leader")?,
        "write-leader" => *peers.values().max().ok_or("no peers")?,
        "disk" => peers["q2"],
        _ => return Err("unknown fault mode".into()),
    };
    let (host, peer) = if let Some(alternate) = input.alternate {
        require(
            input.mode == "process" && alternate == "q1",
            "alternate process target must be q1",
        )?;
        (alternate, peers["q1"])
    } else {
        (
            peers
                .iter()
                .find(|(_, id)| **id == peer)
                .ok_or("unknown target")?
                .0
                .clone(),
            peer,
        )
    };
    Ok(json!({"target":host,"peer":peer}))
}
#[derive(Deserialize)]
struct Event {
    stage: String,
    ids: Vec<u64>,
    count: usize,
    shard_key: String,
}
fn event_ids(row: &Event) -> Result<()> {
    require(
        GROUPS.contains(&row.shard_key.as_str())
            && row.ids.len() == row.count
            && row.count > 0
            && row.count <= 100,
        "invalid writer batch",
    )?;
    let group = GROUPS.iter().position(|s| *s == row.shard_key).unwrap();
    require(
        row.ids.iter().all(|id| ((*id % 100) % 3) as usize == group)
            && row.ids.iter().copied().collect::<BTreeSet<_>>().len() == row.ids.len(),
        "wrong or duplicate customer IDs",
    )
}
fn freeze(path: PathBuf) -> Result<Value> {
    require(path.is_absolute(), "journal path must be absolute")?;
    for ancestor in path.ancestors() {
        require(
            !fs::symlink_metadata(ancestor)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_symlink(),
            "linked journal ancestry",
        )?;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let initial = file.metadata().map_err(|e| e.to_string())?;
    freeze_opened(&path, file, initial)
}

fn freeze_opened(path: &Path, file: File, initial: Metadata) -> Result<Value> {
    require(initial.is_file(), "journal must be regular")?;
    require(
        initial.len() <= 256 * 1024 * 1024,
        "writer journal exceeds bound",
    )?;
    // A live writer may append, but this call inventories only the prefix
    // visible when its descriptor was opened.
    let mut reader = BufReader::new(file.take(initial.len()));
    let mut bytes = Vec::new();
    let mut total = 0;
    let mut pending: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut latest = BTreeMap::new();
    loop {
        bytes.clear();
        // Bound each frame before allocation, and the whole supported 18,000-batch history.
        let n = reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| e.to_string())?;
        total += n;
        require(
            n <= 1024 * 1024 && total <= 256 * 1024 * 1024,
            "writer journal exceeds bound",
        )?;
        if n == 0 || bytes.last() != Some(&b'\n') {
            break;
        }
        require(!bytes.contains(&0), "raw NUL in writer journal")?;
        let row: Event = parse(&bytes)?;
        event_ids(&row)?;
        if row.stage == "attempt" {
            require(
                !pending.contains_key(&row.shard_key) && row.ids.iter().all(|id| seen.insert(*id)),
                "duplicate or overlapping attempt",
            )?;
            pending.insert(row.shard_key, row.ids);
        } else {
            require(
                row.stage == "ack" || row.stage == "ambiguous",
                "unknown writer outcome",
            )?;
            require(
                pending.remove(&row.shard_key).as_ref() == Some(&row.ids),
                "outcome has no matching attempt",
            )?;
            if row.stage == "ack" {
                latest.insert(row.shard_key, row.ids);
            }
        }
    }
    let opened = reader
        .get_ref()
        .get_ref()
        .metadata()
        .map_err(|e| e.to_string())?;
    let current = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    require(
        total as u64 == initial.len()
            && opened.len() >= initial.len()
            && current.len() >= initial.len()
            && current.is_file()
            && current.dev() == initial.dev()
            && current.ino() == initial.ino()
            && opened.dev() == initial.dev()
            && opened.ino() == initial.ino(),
        "writer journal was replaced during capture",
    )?;
    roster(&latest, &GROUPS)?;
    Ok(json!(latest))
}
#[derive(Deserialize)]
struct BarrierPlan {
    frozen: BTreeMap<String, Vec<u64>>,
    clusters: BTreeMap<String, Cluster>,
}
fn barrier_plan(input: BarrierPlan) -> Result<Value> {
    roster(&input.frozen, &GROUPS)?;
    roster(&input.clusters, &HOSTS)?;
    for (group, ids) in &input.frozen {
        event_ids(&Event {
            stage: "ack".into(),
            ids: ids.clone(),
            count: ids.len(),
            shard_key: group.clone(),
        })?;
    }
    let mut identities = BTreeSet::new();
    let mut previous = None;
    let mut requests = Vec::new();
    for host in HOSTS {
        let info = &input.clusters[host];
        require(
            info.peer_id != 0 && identities.insert(info.peer_id),
            "duplicate physical peer",
        )?;
        let local = info.local(true)?;
        require(info.active(), "replicas are not active")?;
        if let Some(ref map) = previous {
            require(map == &local, "replica shard identities disagree")?;
        }
        previous = Some(local.clone());
        for group in GROUPS {
            let mut ids = input.frozen[group].clone();
            ids.sort_unstable();
            requests.push(json!({"host":host,"shard_id":local[group],"ids":ids}));
        }
    }
    Ok(json!(requests))
}
#[derive(Deserialize)]
struct Point {
    id: u64,
}
#[derive(Deserialize)]
struct Barrier {
    requests: Vec<PointRequest>,
    points: Vec<Vec<Point>>,
}
#[derive(Deserialize)]
struct PointRequest {
    host: String,
    shard_id: u32,
    ids: Vec<u64>,
}
fn barrier(input: Barrier) -> Result<Value> {
    require(
        input.requests.len() == 9 && input.points.len() == 9,
        "incomplete physical readback",
    )?;
    let mut slots = BTreeSet::new();
    let mut customers = BTreeSet::new();
    let mut expected_shards = BTreeMap::new();
    for (request, points) in input.requests.iter().zip(input.points) {
        require(
            HOSTS.contains(&request.host.as_str())
                && request.shard_id > 0
                && slots.insert((&request.host, request.shard_id))
                && !request.ids.is_empty(),
            "invalid physical request roster",
        )?;
        let group = ((request.ids[0] % 100) % 3) as usize;
        event_ids(&Event {
            stage: "ack".into(),
            ids: request.ids.clone(),
            count: request.ids.len(),
            shard_key: GROUPS[group].into(),
        })?;
        require(
            customers.insert((&request.host, group)),
            "duplicate physical customer request",
        )?;
        if let Some(previous) = expected_shards.insert(group, (request.shard_id, &request.ids)) {
            require(
                previous == (request.shard_id, &request.ids),
                "replica request identities disagree",
            )?;
        }
        let expected: BTreeSet<_> = request.ids.iter().copied().collect();
        let actual: BTreeSet<_> = points.iter().map(|p| p.id).collect();
        if expected.len() != request.ids.len() || actual.len() != points.len() || expected != actual
        {
            return Ok(json!(false));
        }
    }
    Ok(json!(true))
}
#[derive(Deserialize)]
struct DropPlan {
    old: u64,
    graph: Graph,
    collections: BTreeMap<String, Cluster>,
}
fn drop_plan(input: DropPlan) -> Result<Value> {
    require(input.old != 0, "invalid lost peer")?;
    let peers = input.graph.peers()?;
    require(
        peers.get("q0") != Some(&input.old) && peers.get("q1") != Some(&input.old),
        "lost peer is a surviving owner",
    )?;
    require(
        [peers.get("q0"), peers.get("q1")].contains(&Some(&input.graph.peer_id)),
        "repair must use a surviving peer",
    )?;
    roster(&input.collections, &COLLECTIONS)?;
    let mut actions = Vec::new();
    for name in COLLECTIONS {
        let info = &input.collections[name];
        require(
            info.peer_id == input.graph.peer_id,
            "repair source peer changed",
        )?;
        info.local(true)?;
        let mut seen = BTreeSet::new();
        for shard in &info.remote_shards {
            if shard.peer_id == input.old {
                require(
                    seen.insert(shard.shard_id)
                        && info
                            .local_shards
                            .iter()
                            .any(|s| s.shard_id == shard.shard_id),
                    "invalid lost replica",
                )?;
                actions.push(json!({"collection":name,"body":{"drop_replica":{"shard_id":shard.shard_id,"peer_id":input.old}}}));
            }
        }
    }
    Ok(
        json!({"actions":actions,"remove_peer":input.graph.peers.contains_key(&input.old.to_string())}),
    )
}
#[derive(Deserialize)]
struct Joined {
    old: u64,
    graph: Graph,
}
fn joined(input: Joined) -> Result<Value> {
    let peers = input.graph.peers()?;
    if peers.len() != 3 {
        return Ok(Value::Null);
    }
    require(
        peers["q2"] != input.old,
        "replacement reused the lost disk peer identity",
    )?;
    Ok(json!(peers["q2"]))
}
#[derive(Deserialize)]
struct ReplicatePlan {
    new: u64,
    source: BTreeMap<String, Cluster>,
    target: BTreeMap<String, Cluster>,
}
fn replicate_plan(input: ReplicatePlan) -> Result<Value> {
    require(input.new != 0, "invalid replacement peer")?;
    roster(&input.source, &COLLECTIONS)?;
    roster(&input.target, &COLLECTIONS)?;
    let mut actions = Vec::new();
    let mut source_id = None;
    for name in COLLECTIONS {
        let source = &input.source[name];
        let target = &input.target[name];
        require(
            target.peer_id == input.new && source.peer_id != input.new && source.peer_id != 0,
            "wrong repair peer",
        )?;
        if let Some(id) = source_id {
            require(source.peer_id == id, "repair source changed")?;
        }
        source_id = Some(source.peer_id);
        let source_shards = source.local(true)?;
        let target_shards = target.local(false)?;
        for (group, id) in &target_shards {
            require(
                source_shards.get(group) == Some(id),
                "foreign replacement shard",
            )?;
        }
        for shard in &source.local_shards {
            if !target_shards.contains_key(&shard.shard_key) {
                actions.push(json!({"collection":name,"body":{"replicate_shard":{"shard_id":shard.shard_id,"from_peer_id":source.peer_id,"to_peer_id":input.new,"method":"snapshot"}}}));
            }
        }
    }
    Ok(json!(actions))
}
pub fn check(mode: &str, bytes: &[u8]) -> Result<Value> {
    match mode {
        "ready" => ready(parse(bytes)?),
        "target" => target(parse(bytes)?),
        "freeze" => {
            #[derive(Deserialize)]
            struct Input {
                path: PathBuf,
            }
            freeze(parse::<Input>(bytes)?.path)
        }
        "barrier-plan" => barrier_plan(parse(bytes)?),
        "barrier" => barrier(parse(bytes)?),
        "drop-plan" => drop_plan(parse(bytes)?),
        "joined" => joined(parse(bytes)?),
        "replicate-plan" => replicate_plan(parse(bytes)?),
        _ => Err("unknown recovery policy mode".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn writer_bytes(first: u64) -> Vec<u8> {
        let mut output = Vec::new();
        for (group, id) in GROUPS.iter().zip(first..first + 3) {
            for stage in ["attempt", "ack"] {
                let value = json!({"stage":stage,"ids":[id],"count":1,"shard_key":group});
                output.extend(serde_json::to_vec(&value).unwrap());
                output.push(b'\n');
            }
        }
        output
    }
    #[test]
    fn frozen_opened_prefix_ignores_appended_complete_records() {
        use std::io::Write;
        let directory = tempfile::tempdir_in(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join(".build"),
        )
        .unwrap();
        let path = directory.path().join("writer.jsonl");
        fs::write(&path, writer_bytes(0)).unwrap();
        let file = File::open(&path).unwrap();
        let initial = file.metadata().unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&writer_bytes(100))
            .unwrap();
        let captured = freeze_opened(&path, file, initial).unwrap();
        assert_eq!(captured["customers-0"], json!([0]));
        assert_eq!(freeze(path).unwrap()["customers-0"], json!([100]));
    }
    #[test]
    fn frozen_opened_prefix_rejects_truncation_and_path_replacement() {
        for replaced in [false, true] {
            let directory = tempfile::tempdir_in(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap()
                    .join(".build"),
            )
            .unwrap();
            let path = directory.path().join("writer.jsonl");
            fs::write(&path, writer_bytes(0)).unwrap();
            let file = File::open(&path).unwrap();
            let initial = file.metadata().unwrap();
            if replaced {
                fs::rename(&path, directory.path().join("old.jsonl")).unwrap();
                fs::write(&path, writer_bytes(100)).unwrap();
            } else {
                OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(1)
                    .unwrap();
            }
            assert!(freeze_opened(&path, file, initial).is_err());
        }
    }
    #[test]
    fn exact_unsigned_peer_identity() {
        let input = br#"{"graph":{"peer_id":9007199254740993,"peers":{"9007199254740993":{"uri":"http://q0:6335"},"2":{"uri":"http://q1:6335"},"3":{"uri":"http://q2:6335"}},"raft_info":{"leader":9007199254740993}},"mode":"process","alternate":null}"#;
        assert_eq!(
            check("target", input).unwrap()["peer"].as_u64(),
            Some(9007199254740993)
        );
        let floating = String::from_utf8(input.to_vec()).unwrap().replace(
            "\"peer_id\":9007199254740993",
            "\"peer_id\":9007199254740992.0",
        );
        assert!(check("target", floating.as_bytes()).is_err());
    }
    #[test]
    fn canonical_peer_keys_and_owned_uris() {
        for (key, uri) in [
            ("01", "http://q0:6335"),
            ("1", "http://q0:6335/other"),
            ("1", "https://q0:6335"),
            ("1", "http://q0.foreign:6335"),
        ] {
            let graph: Graph = serde_json::from_value(
                json!({"peer_id":1,"peers":{key:{"uri":uri}},"raft_info":{"leader":1}}),
            )
            .unwrap();
            assert!(graph.peers().is_err());
        }
    }
    #[test]
    fn customer_group_uses_low_two_digits() {
        assert!(
            event_ids(&Event {
                stage: "ack".into(),
                ids: vec![100],
                count: 1,
                shard_key: "customers-0".into()
            })
            .is_ok()
        );
        assert!(
            event_ids(&Event {
                stage: "ack".into(),
                ids: vec![100],
                count: 1,
                shard_key: "customers-1".into()
            })
            .is_err()
        );
    }
}
