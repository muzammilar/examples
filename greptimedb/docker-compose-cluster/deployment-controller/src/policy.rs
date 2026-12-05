use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
type Result<T> = std::result::Result<T, String>;
fn require(test: bool, error: &str) -> Result<()> {
    if test { Ok(()) } else { Err(error.into()) }
}
fn number(v: &Value) -> Result<u64> {
    v.as_u64().ok_or_else(|| "Expected unsigned integer".into())
}
fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Expected nonempty string".into())
}
fn id(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn rows(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().ok_or_else(|| "Expected SQL rows".into())
}
fn regions(v: &Value, width: usize, limit: u64) -> Result<BTreeMap<u64, u64>> {
    let mut result = BTreeMap::new();
    for row in rows(v)? {
        let row = rows(row)?;
        require(row.len() == width, "Unexpected region row width")?;
        let offset = usize::from(width == 4);
        if offset == 1 {
            text(&row[0])?;
        }
        let region = number(&row[offset])?;
        let peer = number(&row[offset + 1])?;
        require(peer < limit, "Unexpected datanode ID")?;
        if width >= 3 {
            require(row[offset + 2] == "ALIVE", "Region is not ALIVE")?;
        }
        require(result.insert(region, peer).is_none(), "Duplicate region")?;
    }
    Ok(result)
}
fn fleet(v: &Value) -> Result<BTreeMap<u64, u64>> {
    let result = regions(v, 3, 5)?;
    require(result.len() == 3, "Expected three distinct fleet regions")?;
    Ok(result)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Container {
    id: String,
    project: String,
    root: String,
    service: String,
    started: String,
    running: bool,
    mounts: Vec<Mount>,
    #[serde(default)]
    token: String,
    #[serde(default)]
    exit_code: i64,
}
#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Mount {
    name: String,
    destination: String,
    rw: bool,
    kind: String,
}
fn container(v: &Value, q: &Value) -> Result<Container> {
    let c: Container = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    require(id(&c.id), "Expected immutable full container ID")?;
    require(
        c.project == text(&q["project"])?
            && c.root == text(&q["root"])?
            && c.service == text(&q["service"])?,
        "Foreign Compose container",
    )?;
    require(
        !c.started.is_empty() && c.started != "0001-01-01T00:00:00Z",
        "Container never started",
    )?;
    chrono::DateTime::parse_from_rfc3339(&c.started).map_err(|e| e.to_string())?;
    if let Some(token) = q.get("token") {
        require(
            token.as_str() == Some(&c.token),
            "Foreign workload invocation",
        )?;
    }
    if let Some(code) = q.get("exit_code") {
        require(code.as_i64() == Some(c.exit_code), "Workload actor failed")?;
    }
    if let Some(before) = q.get("before") {
        let old: Container = serde_json::from_value(before.clone()).map_err(|e| e.to_string())?;
        require(c.id == old.id, "Container was replaced")?;
        if q["same_process"] == true {
            require(c.started == old.started, "Container process restarted")?;
        }
        let mounts = |c: &Container| {
            c.mounts
                .iter()
                .map(|m| (m.name.clone(), m.destination.clone(), m.rw, m.kind.clone()))
                .collect::<BTreeSet<_>>()
        };
        require(mounts(&c) == mounts(&old), "Container storage changed")?;
    }
    if let Some(running) = q.get("running") {
        require(
            running.as_bool() == Some(c.running),
            "Unexpected container running state",
        )?;
    }
    let mut destinations = BTreeSet::new();
    for m in &c.mounts {
        require(
            destinations.insert(&m.destination),
            "Duplicate mount destination",
        )?;
    }
    Ok(c)
}
pub fn evaluate(mode: &str, q: &Value) -> Result<Value> {
    match mode {
        "container" => {
            container(&q["container"], q)?;
            Ok(q["container"].clone())
        }
        "volume" => {
            let c = container(&q["container"], q)?;
            let name = format!("{}_gt-{}", text(&q["project"])?, text(&q["service"])?);
            require(
                c.mounts
                    .iter()
                    .filter(|m| {
                        m.kind == "volume" && m.name == name && m.destination == "/data" && m.rw
                    })
                    .count()
                    == 1,
                "Missing exact datanode volume mount",
            )?;
            let v = &q["volume"];
            require(
                v["name"] == name
                    && v["project"] == q["project"]
                    && v["logical"] == format!("gt-{}", c.service),
                "Foreign volume",
            )?;
            chrono::DateTime::parse_from_rfc3339(text(&v["created"])?)
                .map_err(|e| e.to_string())?;
            let mountpoint = text(&v["mountpoint"])?;
            require(
                std::path::Path::new(mountpoint).is_absolute()
                    && !mountpoint.chars().any(char::is_control)
                    && !std::path::Path::new(mountpoint).components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir | std::path::Component::CurDir
                        )
                    }),
                "Invalid native volume mountpoint",
            )?;
            if let Some(old) = q.get("before_volume") {
                require(old == v, "Volume was replaced or changed")?;
            }
            Ok(v.clone())
        }
        "fault-target" => {
            let map = fleet(&q["rows"])?;
            require(
                map.values().all(|p| *p < 3),
                "Unexpected prefault fleet owner",
            )?;
            Ok(
                json!({"target":map.values().min().unwrap(),"regions":map.keys().collect::<Vec<_>>()}),
            )
        }
        "routes" => {
            // A well-formed non-ALIVE route is pending; malformed/duplicate rows fail.
            let mut pending = false;
            let mut normalized = Vec::new();
            for row in rows(&q["rows"])? {
                let mut row = rows(row)?.clone();
                require(row.len() == 3, "Unexpected route row")?;
                pending |= row[2] != "ALIVE";
                text(&row[2])?;
                row[2] = json!("ALIVE");
                normalized.push(json!(row));
            }
            let map = regions(&json!(normalized), 3, 3)?;
            let expected = rows(&q["regions"])?
                .iter()
                .map(number)
                .collect::<Result<BTreeSet<_>>>()?;
            require(expected.len() == 3, "Invalid frozen fleet region set")?;
            let excluded = match q.get("excluded") {
                Some(v) => {
                    let p = number(v)?;
                    require(p < 3, "Invalid excluded datanode")?;
                    Some(p)
                }
                None => None,
            };
            let ready = !pending
                && map.keys().copied().collect::<BTreeSet<_>>() == expected
                && excluded.is_none_or(|p| !map.values().any(|v| *v == p));
            Ok(json!({"ready":ready}))
        }
        "scale-plan" => {
            let direction = text(&q["direction"])?;
            let map = regions(&q["rows"], 2, 5)?;
            let actions = if direction == "out" {
                require(
                    map.len() == 3 && map.values().all(|p| *p < 3),
                    "Expected three original fleet regions",
                )?;
                map.iter()
                    .take(2)
                    .zip([3, 4])
                    .map(|((r, p), t)| json!([r, p, t]))
                    .collect::<Vec<_>>()
            } else if direction == "in" {
                require(
                    map.values().all(|p| *p >= 3),
                    "Drain query included an unrelated owner",
                )?;
                rows(&q["rows"])?
                    .iter()
                    .map(|row| {
                        let r = row[0].as_u64().unwrap();
                        json!([r, row[1], r % 3])
                    })
                    .collect()
            } else {
                return Err("Unknown scale direction".into());
            };
            Ok(json!(actions))
        }
        "drained" => {
            require(
                rows(&q["rows"])?.is_empty(),
                "Departing datanodes still own regions",
            )?;
            Ok(json!(true))
        }
        "migration" => {
            let rows = rows(&q["rows"])?;
            let target = number(&q["target"])?;
            require(target < 5, "Invalid migration target")?;
            require(rows.len() <= 1, "Duplicate migration routes")?;
            if rows.is_empty() {
                return Ok(json!(false));
            }
            let row = self::rows(&rows[0])?;
            require(row.len() == 2, "Unexpected migration row")?;
            Ok(json!(
                number(&row[0])? == target && text(&row[1])? == "ALIVE"
            ))
        }
        _ => Err("Unknown controller mode".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_and_missing_regions_refuse() {
        for r in [
            json!([[1, 0, "ALIVE"], [1, 0, "ALIVE"], [1, 0, "ALIVE"]]),
            json!([[1, 0, "ALIVE"]]),
        ] {
            assert!(evaluate("fault-target", &json!({"rows":r})).is_err());
        }
    }
    #[test]
    fn route_set_is_exact() {
        let q = json!({"rows":[[1,1,"ALIVE"],[2,2,"ALIVE"],[4,2,"ALIVE"]],"regions":[1,2,3],"excluded":0});
        assert_eq!(evaluate("routes", &q).unwrap()["ready"], false);
    }
    #[test]
    fn scale_drains_every_selected_region() {
        assert_eq!(
            evaluate(
                "scale-plan",
                &json!({"direction":"in","rows":[[8,4],[9,3]]})
            )
            .unwrap(),
            json!([[8, 4, 2], [9, 3, 0]])
        );
        assert!(evaluate("drained", &json!({"rows":[[8]]})).is_err());
    }
    #[test]
    fn integer_shape_is_strict() {
        assert!(
            evaluate(
                "fault-target",
                &json!({"rows":[[1,0.0,"ALIVE"],[2,1,"ALIVE"],[3,2,"ALIVE"]]})
            )
            .is_err()
        );
    }
}
