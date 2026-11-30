//! Validate Ceph placement, daemon identity and the allowed recovery transition.
use super::{field, invalid, string};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, io};
use uuid::Uuid;

const GUESTS: [&str; 3] = ["0", "1", "2"];
const VERSION_COUNTS: [(&str, u64); 5] = [
    ("mgr", 2),
    ("mon", 3),
    ("osd", 9),
    ("rgw", 3),
    ("overall", 17),
];

pub(super) struct State<'a> {
    fsid: &'a str,
    osds: &'a Map<String, Value>,
    guests: &'a Map<String, Value>,
}

fn object(value: &Value) -> io::Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| invalid("Expected a native object"))
}

fn uuid(value: &Value) -> io::Result<&str> {
    let text = string(value)?;
    if Uuid::parse_str(text).is_ok_and(|value| value.hyphenated().to_string() == text) {
        return Ok(text);
    }
    Err(invalid("Invalid canonical UUID in native state"))
}

fn units(guest: &Value) -> io::Result<&Map<String, Value>> {
    object(field(guest, "units")?)
}

fn positive(value: &Value) -> bool {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .is_some_and(|value| value > 0)
}

fn validate_versions(value: &Value) -> io::Result<()> {
    let versions = object(value)?;
    if versions.len() != VERSION_COUNTS.len() {
        return Err(invalid("Incomplete native daemon version inventory"));
    }
    for (name, expected) in VERSION_COUNTS {
        let mut count = 0_u64;
        for (version, reported) in object(field(value, name)?)? {
            if !version.starts_with("ceph version 20.2.5 ") {
                return Err(invalid(
                    "Native daemon version differs from the pinned release",
                ));
            }
            let n = reported
                .as_u64()
                .filter(|&n| n > 0)
                .ok_or_else(|| invalid("Invalid native daemon count"))?;
            count = count
                .checked_add(n)
                .ok_or_else(|| invalid("Native daemon count overflow"))?;
        }
        if count != expected {
            return Err(invalid(format!(
                "Native {name} version count differs from lab topology"
            )));
        }
    }
    Ok(())
}

impl<'a> State<'a> {
    pub(super) fn validate(value: &'a Value) -> io::Result<Self> {
        let fsid = uuid(field(value, "fsid")?)?;
        let guests = object(field(value, "guests")?)?;
        let osds = object(field(value, "osds")?)?;
        if guests.len() != GUESTS.len() || GUESTS.iter().any(|node| !guests.contains_key(*node)) {
            return Err(invalid("Missing native guest identity"));
        }
        if osds.len() != 9 {
            return Err(invalid("Missing native OSD identity"));
        }
        let mut disks = BTreeSet::new();
        for (id, osd) in osds {
            if !id
                .parse::<u64>()
                .is_ok_and(|number| number.to_string() == *id)
                || !disks.insert(uuid(field(osd, "uuid")?)?)
            {
                return Err(invalid("Invalid or duplicate OSD identity"));
            }
        }
        let mut boots = BTreeSet::new();
        for (node, guest) in guests {
            if !boots.insert(uuid(field(guest, "boot_id")?)?) {
                return Err(invalid("Duplicate guest boot identity"));
            }
            let host = format!("ceph{node}");
            let mut expected = BTreeSet::from([
                format!("ceph-mon@{host}.service"),
                format!("ceph-radosgw@rgw.{host}.service"),
            ]);
            for (number, osd) in osds {
                if field(osd, "host")? == host.as_str() {
                    expected.insert(format!("ceph-osd@{number}.service"));
                }
            }
            if expected.len() != 5 {
                return Err(invalid("Expected exactly three native OSDs on each guest"));
            }
            if node != "2" {
                expected.insert(format!("ceph-mgr@{host}.service"));
            }
            let units = units(guest)?;
            if units.len() != expected.len()
                || expected.iter().any(|name| !units.contains_key(name))
            {
                return Err(invalid("Incomplete native service inventory"));
            }
            for unit in units.values() {
                if field(unit, "ActiveState")? != "active"
                    || field(unit, "SubState")? != "running"
                    || !positive(field(unit, "MainPID")?)
                    || !positive(field(unit, "ExecMainStartTimestampMonotonic")?)
                {
                    return Err(invalid("Native service not running"));
                }
            }
        }
        validate_versions(field(value, "versions")?)?;
        Ok(Self { fsid, osds, guests })
    }

    pub(super) fn identity(&self) -> Value {
        json!({"fsid": self.fsid, "osds": self.osds})
    }

    fn disk_transition(&self, after: &Self, replaced: Option<&str>) -> io::Result<()> {
        if self.fsid != after.fsid || self.osds.keys().ne(after.osds.keys()) {
            return Err(invalid("Native cluster or OSD set changed"));
        }
        if replaced.is_some_and(|id| !self.osds.contains_key(id)) {
            return Err(invalid("Replacement OSD is absent from the original state"));
        }
        for (id, before) in self.osds {
            let current = &after.osds[id];
            if current["host"] != before["host"] {
                return Err(invalid("Native OSD host changed"));
            }
            let changed = current["uuid"] != before["uuid"];
            if Some(id.as_str()) == replaced {
                if !changed {
                    return Err(invalid("Replacement reused the old OSD UUID"));
                }
            } else if changed {
                return Err(invalid("Unrelated native OSD identity changed"));
            }
        }
        Ok(())
    }

    pub(super) fn transition(
        &self,
        after: &Self,
        rebooted: &[&str],
        replaced: Option<&str>,
    ) -> io::Result<()> {
        self.disk_transition(after, replaced)?;
        if rebooted.iter().any(|node| !self.guests.contains_key(*node)) {
            return Err(invalid(
                "Declared rebooted guest is absent from the original state",
            ));
        }
        let replaced_unit = replaced.map(|id| format!("ceph-osd@{id}.service"));
        for (node, before) in self.guests {
            let current = &after.guests[node];
            let changed = before["boot_id"] != current["boot_id"];
            if rebooted.contains(&node.as_str()) {
                if !changed {
                    return Err(invalid("Declared crashed guest did not reboot"));
                }
                if self
                    .guests
                    .values()
                    .any(|old| old["boot_id"] == current["boot_id"])
                {
                    return Err(invalid("Rebooted guest reused a prior boot identity"));
                }
                continue;
            }
            if changed {
                return Err(invalid("Surviving guest rebooted"));
            }
            let after_units = units(current)?;
            for (name, old) in units(before)? {
                if replaced_unit.as_ref() != Some(name) && after_units.get(name) != Some(old) {
                    return Err(invalid(format!(
                        "Surviving native process restarted: {name}"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn optional_string<'a>(value: &'a Value, name: &str) -> io::Result<Option<&'a str>> {
    let Some(value) = value.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        Ok(None)
    } else {
        string(value).map(Some)
    }
}

pub(super) fn evaluate(operation: &str, request: &Value) -> io::Result<Value> {
    if operation == "identity" {
        return Ok(State::validate(request)?.identity());
    }
    let before = State::validate(field(request, "before")?)?;
    let after = State::validate(field(request, "after")?)?;
    match operation {
        "survivors" => {
            let guest = optional_string(request, "guest")?;
            let disk = optional_string(request, "replaced_osd")?;
            before.transition(&after, guest.as_slice(), disk)?;
        }
        "cold-reopen" => {
            if before.osds != after.osds {
                return Err(invalid("Native OSDs changed during retained restart"));
            }
            before.transition(&after, &GUESTS, None)?;
        }
        _ => return Err(invalid("Unknown native state operation")),
    }
    Ok(Value::Null)
}
