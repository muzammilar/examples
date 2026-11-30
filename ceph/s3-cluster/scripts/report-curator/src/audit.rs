//! Validate native Ceph placement and scrub receipts saved by the recovery controller.
use super::{array, counter, field, invalid, string};
use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

const HOSTS: [&str; 3] = ["ceph0", "ceph1", "ceph2"];

fn scrub_time(value: &Value) -> io::Result<DateTime<FixedOffset>> {
    let timestamp = value
        .as_str()
        .ok_or_else(|| invalid("Invalid deep-scrub timestamp"))?;
    DateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%.f%z")
        .map_err(|error| invalid(format!("Invalid deep-scrub timestamp: {error}")))
}

pub(super) fn validate(value: &Value, native_osds: &Value) -> io::Result<()> {
    let mut hosts = BTreeMap::new();
    for osd in array(field(value, "osd_metadata")?)? {
        let id = field(osd, "id")?;
        let id = match id.as_str() {
            Some(id) => id.parse::<u64>().map_err(io::Error::other)?,
            None => counter(id)?,
        };
        if hosts.insert(id, string(field(osd, "hostname")?)?).is_some() {
            return Err(invalid("Duplicate native OSD ID"));
        }
    }
    let native_osds = native_osds
        .as_object()
        .ok_or_else(|| invalid("Missing native OSD identity"))?;
    if hosts.len() != 9 || native_osds.len() != hosts.len() {
        return Err(invalid("Native OSD host inventory differs"));
    }
    for (name, osd) in native_osds {
        let id = name.parse::<u64>().map_err(io::Error::other)?;
        if &id.to_string() != name || hosts.get(&id).copied() != Some(string(field(osd, "host")?)?)
        {
            return Err(invalid(
                "Native OSD host inventory does not match the fixture",
            ));
        }
    }

    let reports = array(field(value, "pg_reports")?)?;
    let count = reports.len() as u64;
    let status = field(field(value, "status")?, "pgmap")?;
    if field(value, "deep_scrub")?.as_bool() != Some(true)
        || counter(field(value, "pgs")?)? != count
        || counter(field(status, "num_pgs")?)? != count
        || reports.is_empty()
    {
        return Err(invalid("Missing deep-scrub coverage"));
    }
    let previous = field(value, "deep_scrub_before")?
        .as_object()
        .ok_or_else(|| invalid("Missing pre-scrub PG coverage"))?;
    let mut reported = BTreeSet::new();
    for pg in reports {
        let pgid = string(field(pg, "pgid")?)?;
        if !reported.insert(pgid) || !previous.contains_key(pgid) {
            return Err(invalid("PG coverage changed"));
        }
        let acting = array(field(pg, "acting")?)?;
        let mut placement = BTreeSet::new();
        for osd in acting {
            let id = counter(osd)?;
            placement.insert(
                hosts
                    .get(&id)
                    .ok_or_else(|| invalid("Unknown acting OSD"))?,
            );
        }
        let stats = field(pg, "stat_sum")?;
        if field(pg, "state")?.as_str() != Some("active+clean")
            || acting.len() != 3
            || placement.len() != 3
            || scrub_time(field(pg, "last_deep_scrub_stamp")?)? <= scrub_time(&previous[pgid])?
            || counter(field(stats, "num_scrub_errors")?)? != 0
        {
            return Err(invalid("Native placement/checksum recovery incomplete"));
        }
    }
    if previous.len() != reported.len() {
        return Err(invalid("PG coverage changed"));
    }

    let pools = array(field(value, "pools")?)?;
    if pools.is_empty() {
        return Err(invalid("Pool durability/placement changed"));
    }
    let mut pool_pgs = 0_u64;
    for pool in pools {
        let pg_num = counter(field(pool, "pg_num")?)?;
        if counter(field(pool, "size")?)? != 3
            || counter(field(pool, "min_size")?)? != 2
            || pg_num != counter(field(pool, "pg_num_target")?)?
            || counter(field(pool, "pgp_num")?)? != counter(field(pool, "pgp_num_target")?)?
        {
            return Err(invalid("Pool durability/placement changed"));
        }
        pool_pgs = pool_pgs
            .checked_add(pg_num)
            .ok_or_else(|| invalid("Pool PG count overflow"))?;
    }
    if pool_pgs != count {
        return Err(invalid("Pool totals do not match deep-scrub coverage"));
    }
    let quorum = array(field(field(value, "quorum")?, "quorum_names")?)?
        .iter()
        .map(string)
        .collect::<io::Result<BTreeSet<_>>>()?;
    if quorum != BTreeSet::from(HOSTS) {
        return Err(invalid("MON quorum incomplete"));
    }
    Ok(())
}
