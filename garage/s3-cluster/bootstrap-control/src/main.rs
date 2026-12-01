//! Decide the fixed local nine-peer bootstrap plan; never execute native tools.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env,
    io::{self, Read, Write},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    peers: Vec<String>,
    marker: Option<Marker>,
}
#[derive(Deserialize)]
struct Marker {
    peers: Vec<String>,
}
#[derive(Serialize)]
struct Plan {
    fresh: bool,
    peers: Vec<String>,
    actions: Vec<Vec<String>>,
}
fn identities(peers: &[String]) -> Result<Vec<&str>, String> {
    if peers.len() != 9 {
        return Err("Expected exactly nine Garage peers".into());
    }
    let mut ids = BTreeSet::new();
    let mut ordered = Vec::new();
    for (i, peer) in peers.iter().enumerate() {
        let (id, address) = peer.split_once('@').ok_or("Expected ID@garageN:3901")?;
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || address != format!("garage{i}:3901")
            || !ids.insert(id)
        {
            return Err("Invalid, duplicate or misplaced Garage peer identity".into());
        }
        ordered.push(id);
    }
    Ok(ordered)
}
fn plan(request: Request) -> Result<Plan, String> {
    let ids = identities(&request.peers)?;
    if let Some(marker) = request.marker {
        if identities(&marker.peers)? != ids {
            return Err("Node identities changed; use the complete clean lifecycle".into());
        }
        return Ok(Plan {
            fresh: false,
            peers: request.peers,
            actions: Vec::new(),
        });
    }
    let mut actions = Vec::new();
    for peer in request.peers.iter().skip(1) {
        actions.push(vec!["node".into(), "connect".into(), peer.clone()]);
    }
    for (i, id) in ids.iter().enumerate() {
        actions.push(vec![
            "layout".into(),
            "assign".into(),
            "--zone".into(),
            format!("zone{}", i / 3),
            "--capacity".into(),
            "4G".into(),
            (*id).into(),
        ]);
    }
    for args in [
        vec!["layout", "apply", "--version", "1"],
        vec![
            "key",
            "import",
            "--yes",
            "@access-key",
            "@secret-key",
            "-n",
            "lab-client",
        ],
        vec!["key", "allow", "@access-key", "--create-bucket"],
        vec!["bucket", "create", "lab-objects"],
        vec![
            "bucket",
            "allow",
            "--read",
            "--write",
            "--owner",
            "--key",
            "@access-key",
            "lab-objects",
        ],
    ] {
        actions.push(args.into_iter().map(str::to_owned).collect());
    }
    Ok(Plan {
        fresh: true,
        peers: request.peers,
        actions,
    })
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let mut stdout = io::stdout().lock();
    if args.as_slice() == ["--source-sha256"] {
        writeln!(stdout, "{}", env!("BOOTSTRAP_SOURCE_SHA256"))?;
    } else {
        if !args.is_empty() {
            return Err("Usage: garage-bootstrap-plan < request.json".into());
        }
        let mut bytes = Vec::new();
        io::stdin().take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 64 * 1024 {
            return Err("Bootstrap request exceeds64KiB".into());
        }
        let result = plan(serde_json::from_slice(&bytes)?)?;
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
    }
    stdout.flush()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn peers() -> Vec<String> {
        (0..9).map(|i| format!("{i:064x}@garage{i}:3901")).collect()
    }
    #[test]
    fn fresh_plan_has_fixed_order_and_three_zones() {
        let result = plan(Request {
            peers: peers(),
            marker: None,
        })
        .unwrap();
        assert!(result.fresh);
        assert_eq!(result.actions.len(), 22);
        for i in 0..9 {
            assert_eq!(result.actions[8 + i][3], format!("zone{}", i / 3));
        }
        assert_eq!(result.actions[17], ["layout", "apply", "--version", "1"]);
        assert_eq!(
            result.actions.last().unwrap().last().unwrap(),
            "lab-objects"
        );
    }
    #[test]
    fn retained_has_no_mutations_and_rejects_changed_or_duplicate_rosters() {
        assert!(
            !plan(Request {
                peers: peers(),
                marker: Some(Marker { peers: peers() })
            })
            .unwrap()
            .fresh
        );
        let mut changed = peers();
        changed[0] = format!("{:064x}@garage0:3901", 99);
        assert!(
            plan(Request {
                peers: changed,
                marker: Some(Marker { peers: peers() })
            })
            .is_err()
        );
        let mut duplicate = peers();
        duplicate[1] = format!("{:064x}@garage1:3901", 0);
        assert!(identities(&duplicate).is_err());
        assert!(
            plan(Request {
                peers: duplicate.clone(),
                marker: Some(Marker { peers: duplicate })
            })
            .is_err()
        );
    }
    #[test]
    fn malformed_peer_shapes_fail_closed() {
        for value in [
            "",
            "abc@garage0:3901",
            &format!("{:064x}@foreign:3901", 0),
            &format!("{:064x}@garage0:3902", 0),
        ] {
            let mut values = peers();
            values[0] = value.into();
            assert!(identities(&values).is_err());
        }
        assert!(identities(&peers()[..8]).is_err());
        let mut values = peers();
        values.swap(0, 1);
        assert!(identities(&values).is_err());
    }
}
