//! Verify physical native replicas; never decode SeaweedFS storage formats.
use crate::{LocalHttp, Record, Result, expected, require, save, seaweed_placement};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path, time::Instant};
fn filer_url(key: &str) -> Result<String> {
    let mut url = reqwest::Url::parse("http://filer0:8888/buckets/lab-objects/")?;
    url.path_segments_mut()
        .map_err(|_| "invalid filer URL")?
        .pop_if_empty()
        .extend(key.split('/'));
    url.set_query(Some("metadata=true"));
    Ok(url.to_string())
}
fn volume_url(node: usize, fid: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(&format!("http://volume{node}:8080/"))?;
    url.path_segments_mut()
        .map_err(|_| "invalid volume URL")?
        .pop_if_empty()
        .push(fid);
    url.set_query(Some("proxied=true"));
    Ok(url.to_string())
}
fn metadata(http: &LocalHttp, key: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&http.get(&filer_url(key)?)?)?)
}
fn native_number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .ok_or_else(|| "invalid native nonnegative integer".into())
}
fn one(
    http: &LocalHttp,
    locations: &BTreeMap<String, Vec<usize>>,
    value: &Record,
) -> Result<Value> {
    let meta = metadata(http, &value.key)?;
    let size = native_number(&meta["FileSize"])?;
    require(
        size == value.size,
        format!("native filer size mismatch: {}", value.key),
    )?;
    let mut chunks = meta
        .get("chunks")
        .filter(|v| !v.is_null())
        .map(|v| v.as_array().ok_or("invalid chunks"))
        .transpose()?
        .cloned()
        .unwrap_or_default();
    for chunk in &chunks {
        if let Some(offset) = chunk.get("offset") {
            native_number(offset)?;
        }
    }
    chunks.sort_by_key(|c| {
        c.get("offset")
            .map(|v| native_number(v).expect("validated offset"))
            .unwrap_or(0)
    });
    if chunks.is_empty() {
        let data = base64::engine::general_purpose::STANDARD
            .decode(meta.get("Content").and_then(Value::as_str).unwrap_or(""))?;
        require(
            data.len() as u64 == value.size
                && format!("{:x}", Sha256::digest(&data)) == value.sha256,
            format!("inline metadata body mismatch: {}", value.key),
        )?;
        return Ok(json!({"bytes":data.len(), "inline":1, "chunks":0}));
    }
    let mut hashes = [Sha256::new(), Sha256::new(), Sha256::new()];
    let mut cursor = 0u64;
    for chunk in &chunks {
        require(
            chunk
                .get("is_chunk_manifest")
                .is_none_or(|v| !v.as_bool().unwrap_or(true))
                && chunk
                    .get("cipher_key")
                    .is_none_or(|v| v.is_null() || v.as_str() == Some("")),
            format!(
                "this unencrypted bounded corpus must contain direct chunks: {}",
                value.key
            ),
        )?;
        require(
            chunk
                .get("offset")
                .map(native_number)
                .transpose()?
                .unwrap_or(0)
                == cursor,
            format!("unexpected chunk overlap/hole: {}", value.key),
        )?;
        let fid = chunk["file_id"].as_str().ok_or("chunk lacks file ID")?;
        let volume = fid.split(',').next().ok_or("missing volume ID")?;
        let nodes = locations
            .get(volume)
            .ok_or("chunk volume missing from native topology")?;
        require(
            nodes.len() == 3
                && nodes
                    .iter()
                    .map(|n| n / 3)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == 3,
            format!("expected three native zone replicas: {volume}"),
        )?;
        let chunk_size = native_number(&chunk["size"])?;
        for node in nodes {
            let data = http.get(&volume_url(*node, fid)?)?;
            require(
                data.len() as u64 == chunk_size,
                format!("replica chunk length mismatch: {}", value.key),
            )?;
            hashes[node / 3].update(data);
        }
        cursor = cursor
            .checked_add(chunk_size)
            .ok_or("native chunk length overflow")?;
    }
    require(
        cursor == value.size
            && hashes
                .into_iter()
                .all(|h| format!("{:x}", h.finalize()) == value.sha256),
        format!("one or more physical zone copies differ: {}", value.key),
    )?;
    Ok(json!({"bytes":cursor, "inline":0, "chunks":chunks.len()}))
}
pub fn audit(root: &Path) -> Result<Value> {
    let http = LocalHttp::with_timeout(30)?;
    let statuses = (0..9)
        .map(|n| {
            Ok(serde_json::from_slice(
                &http.get(&format!("http://volume{n}:8080/status?pretty=y"))?,
            )?)
        })
        .collect::<Result<Vec<Value>>>()?;
    let placement = seaweed_placement(&statuses)?;
    let locations = placement
        .into_iter()
        .map(|(id, copies)| {
            Ok((
                id,
                copies
                    .iter()
                    .map(|r| {
                        r["node"]
                            .as_u64()
                            .map(|n| n as usize)
                            .ok_or("invalid native node")
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let (expected, mut required) = expected(root, root.join("churn.jsonl").exists())?;
    let mut observations = vec![root.join("multipart-published.json")];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("fault-multipart-")
        {
            observations.push(entry.path().join("multipart-published.json"));
        }
    }
    let mut confirmed = BTreeMap::new();
    for path in observations {
        if path.exists() {
            for value in serde_json::from_slice::<Vec<Record>>(&fs::read(&path)?)? {
                require(
                    expected.get(&value.key) == Some(&value),
                    "Multipart observation differs from witnessed attempt",
                )?;
                confirmed.insert(value.key.clone(), value);
            }
        }
    }
    if !confirmed.is_empty() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(async {
                let reader = crate::workload::Store::new(root)?;
                for (key, value) in confirmed {
                    reader.get(&value).await?;
                    required.insert(key);
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            })?;
    }
    let start = Instant::now();
    let probe = metadata(&http, "data/large/00000000")?["chunks"][0]["file_id"]
        .as_str()
        .ok_or("negative control lacks direct chunk")?
        .to_owned();
    let nodes = locations
        .get(probe.split(',').next().ok_or("invalid probe file ID")?)
        .ok_or("probe volume absent")?;
    let wrong = (0..9)
        .find(|n| !nodes.contains(n))
        .ok_or("no non-owner for negative control")?;
    match http.get(&volume_url(wrong, &probe)?) {
        Err(error)
            if error
                .downcast_ref::<reqwest::Error>()
                .and_then(|e| e.status())
                .is_some_and(|s| s.as_u16() == 404) => {}
        Err(error) => return Err(error),
        Ok(_) => return Err("non-owner served a proxied copy; replica audit is invalid".into()),
    }
    let keys = required.into_iter().collect::<Vec<_>>();
    let values = std::thread::scope(|scope| {
        let handles = (0..16)
            .map(|worker| {
                let http = &http;
                let locations = &locations;
                let expected = &expected;
                let keys = &keys;
                scope.spawn(move || {
                    keys.iter()
                        .skip(worker)
                        .step_by(16)
                        .map(|key| one(http, locations, &expected[key]))
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect::<Vec<_>>();
        let mut values = Vec::new();
        for handle in handles {
            values.extend(
                handle
                    .join()
                    .map_err(|_| "replica audit worker panicked")??,
            );
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(values)
    })?;
    let count = |key: &str| {
        values
            .iter()
            .map(|v| v[key].as_u64().unwrap_or(0))
            .sum::<u64>()
    };
    let report = json!({"objects":values.len(), "logical_bytes":count("bytes"), "physical_zone_body_bytes_verified":3 * values.iter().filter(|v| v["inline"] == 0).map(|v| v["bytes"].as_u64().unwrap_or(0)).sum::<u64>(), "inline_objects_verified_from_metadata":count("inline"), "direct_replica_chunk_reads":3 * count("chunks"), "mismatched_objects":0, "non_owner_negative_control":true, "seconds":start.elapsed().as_secs_f64()});
    save(root, "replica-byte-audit", &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protobuf_integer_strings_match_native_numbers() {
        assert_eq!(native_number(&json!("8388608")).unwrap(), 8388608);
        assert_eq!(native_number(&json!(8388608)).unwrap(), 8388608);
        assert!(native_number(&json!("-1")).is_err());
        assert!(native_number(&Value::Null).is_err());
    }
    #[test]
    fn native_paths_escape_unicode_and_never_change_authority() {
        let route = reqwest::Url::parse(&filer_url("cases/unicode/café + %.bin").unwrap()).unwrap();
        assert_eq!(route.host_str(), Some("filer0"));
        assert!(route.path().contains("caf%C3%A9"));
        assert!(route.path().contains("%25"));
        let route = reqwest::Url::parse(&volume_url(0, "3,abc%?x").unwrap()).unwrap();
        assert_eq!(route.query(), Some("proxied=true"));
        assert_eq!(route.host_str(), Some("volume0"));
    }
}
