//! Admission for certificate-only kind contexts and local build/teardown evidence.
use crate::invalid;
use serde_json::{Value, json};
use std::{io, path::Path};

fn binding<'a>(rows: &'a Value, name: &str, member: &str) -> Option<&'a Value> {
    let [row] = rows.as_array()?.as_slice() else {
        return None;
    };
    (row["name"] == name).then(|| row.get(member)).flatten()
}

fn exact_keys(value: &Value, expected: &[&str]) -> bool {
    value.as_object().is_some_and(|fields| {
        fields.len() == expected.len() && expected.iter().all(|key| fields.contains_key(*key))
    })
}

fn context_matches(root: &Path, context: &str) -> bool {
    root.file_name()
        .and_then(|part| part.to_str())
        .is_some_and(|system| {
            ["clickstack", "signoz", "openobserve", "grafana"].contains(&system)
                && format!("kind-{system}-incident") == context
        })
}

pub fn private_context(
    root: &Path,
    configuration: &Value,
    expected: &str,
    ports: Option<&[Value]>,
) -> io::Result<Value> {
    if !context_matches(root, expected) {
        return Err(invalid("Unexpected private context for this platform"));
    }
    let context = binding(&configuration["contexts"], expected, "context")
        .ok_or_else(|| invalid("Private kubeconfig contains unexpected contexts"))?;
    if !exact_keys(context, &["cluster", "user"]) {
        return Err(invalid(
            "Private context has unexpected cluster/user binding",
        ));
    }
    let cluster = context["cluster"]
        .as_str()
        .filter(|s| !s.is_empty())
        .and_then(|name| binding(&configuration["clusters"], name, "cluster"))
        .ok_or_else(|| invalid("Private context has no unique cluster binding"))?;
    if !exact_keys(cluster, &["server", "certificate-authority-data"])
        || cluster["certificate-authority-data"] != true
    {
        return Err(invalid(
            "Private cluster requires embedded CA and no proxy or TLS overrides",
        ));
    }
    let port = cluster["server"]
        .as_str()
        .and_then(|s| s.strip_prefix("https://127.0.0.1:"))
        .filter(|s| {
            !s.is_empty()
                && s.bytes().all(|c| c.is_ascii_digit())
                && s.parse::<u16>().is_ok_and(|p| p > 0)
        })
        .ok_or_else(|| invalid("Private context does not address this owned kind API"))?;
    let credentials = context["user"]
        .as_str()
        .filter(|s| !s.is_empty())
        .and_then(|name| binding(&configuration["users"], name, "user"))
        .ok_or_else(|| invalid("Private context has no unique user binding"))?;
    if !exact_keys(credentials, &["client-certificate-data", "client-key-data"])
        || credentials["client-certificate-data"] != true
        || credentials["client-key-data"] != true
    {
        return Err(invalid(
            "Expected the owned kind client-certificate identity",
        ));
    }
    if ports.is_some_and(|rows| {
        !rows
            .iter()
            .any(|entry| entry["HostIp"] == "127.0.0.1" && entry["HostPort"] == port)
    }) {
        return Err(invalid(
            "Private context does not address this owned kind API",
        ));
    }
    Ok(json!(true))
}

fn lower_hex_64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn teardown(
    root: &Path,
    receipt: &Value,
    context: &str,
    id: &str,
    witnesses: &Value,
) -> io::Result<Value> {
    if !context_matches(root, context)
        || !lower_hex_64(id)
        || receipt["cluster_id"] != id
        || receipt["context"] != context
        || receipt["verified"] != true
        || !witnesses
            .as_object()
            .is_some_and(|m| m.values().all(|v| v.as_str().is_some_and(lower_hex_64)))
        || receipt["witnesses"] != *witnesses
    {
        return Err(invalid(
            "Verified teardown receipt does not match owned cluster",
        ));
    }
    Ok(json!(true))
}

pub fn reuse_build(receipt: &Value, image: &str, id: Option<&str>, input_hash: &str) -> Value {
    json!(
        id.is_some_and(
            |value| value.strip_prefix("sha256:").is_some_and(lower_hex_64)
                && receipt["image_id"] == value
        ) && lower_hex_64(input_hash)
            && !image.is_empty()
            && receipt["input_manifest_sha256"] == input_hash
            && receipt["image"] == image
    )
}
