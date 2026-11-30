//! Verified local manifest aliases. `ctr --digests` can name a wrapper index
//! instead of a built image's runnable manifest; never force-replace a reference.
use crate::{Result, cluster::Lab, oci_image::SelectedImage, state};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Target {
    reference: String,
    media_type: String,
    digest: String,
}
fn parse_listing(text: &str, reference: &str) -> Result<Option<Target>> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = lines
        .next()
        .ok_or("Missing native ctr image-list header")?
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>();
    if header != ["REF", "TYPE", "DIGEST"] {
        return Err("Unsupported native ctr image-list columns".into());
    }
    let mut found = None;
    for line in lines {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 3 || fields[0] != reference || found.is_some() {
            return Err("Native filtered image inventory is unexpected/ambiguous".into());
        }
        let digest = fields[2];
        if digest.len() != 71
            || !digest.starts_with("sha256:")
            || !digest[7..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("Malformed native image target digest".into());
        }
        found = Some(Target {
            reference: reference.into(),
            media_type: fields[1].into(),
            digest: digest.into(),
        });
    }
    Ok(found)
}
fn lookup(lab: &Lab, node_id: &str, reference: &str) -> Result<Option<Target>> {
    if reference.is_empty()
        || !reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./:_-@".contains(&b))
    {
        return Err("Unexpected native image reference/filter input".into());
    }
    let filter = format!("name=={reference:?}");
    let text = lab.run(
        "docker",
        &[
            "exec",
            node_id,
            "ctr",
            "--namespace",
            "k8s.io",
            "images",
            "ls",
            &filter,
        ],
        None,
        30,
    )?;
    parse_listing(&text, reference)
}
fn required(target: Option<Target>, selected: &SelectedImage) -> Result<Target> {
    let target = target.ok_or("Required native image reference is absent")?;
    if target.digest != selected.manifest_digest
        || ![
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v2+json",
        ]
        .contains(&target.media_type.as_str())
    {
        return Err("Native reference is not the verified runnable manifest; preserve it".into());
    }
    Ok(target)
}
fn node_id<'a>(owner: &'a Value, node: &str) -> Result<&'a str> {
    let id = owner["nodes"][node]["Id"]
        .as_str()
        .ok_or("Owned alias node ID")?;
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid immutable alias node ID".into());
    }
    Ok(id)
}
pub fn verify(
    lab: &Lab,
    owner: &Value,
    node: &str,
    source: &str,
    target: &str,
    selected: &SelectedImage,
) -> Result<Value> {
    lab.bind(owner)?;
    lab.owner(false)?;
    let id = node_id(owner, node)?;
    let source = required(lookup(lab, id, source)?, selected)?;
    let alias = required(lookup(lab, id, target)?, selected)?;
    Ok(
        json!({"node_id":id,"source":source,"alias":alias,"scope":"Native exact-reference runnable-manifest descriptor readback; CRI configuration is checked separately"}),
    )
}
pub fn ensure(
    lab: &Lab,
    owner: &Value,
    node: &str,
    source: &str,
    target: &str,
    selected: &SelectedImage,
) -> Result<Value> {
    lab.bind(owner)?;
    lab.owner(false)?;
    let id = node_id(owner, node)?;
    let source_proof = required(lookup(lab, id, source)?, selected)?;
    if let Some(alias) = lookup(lab, id, target)? {
        required(Some(alias), selected)?;
        return verify(lab, owner, node, source, target, selected);
    }
    let directory = lab.results.join("native-image-aliases");
    state::real_tree(&directory, true)?;
    fs::create_dir_all(&directory)?;
    let token = state::unique_name()?;
    let request = directory.join(format!("{token}.request.json"));
    state::write_json_once(
        &request,
        &json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":owner["generation"],"node":node,"node_id":id,"source":source_proof,"target":target,"manifest_digest":selected.manifest_digest,"image_config_digest":selected.image_config_digest,"mutation":"ctr images tag --local without --force; native create-only semantics"}),
    )?;
    let result = (|| -> Result<Value> {
        lab.run(
            "docker",
            &[
                "exec",
                id,
                "ctr",
                "--namespace",
                "k8s.io",
                "images",
                "tag",
                "--local",
                source,
                target,
            ],
            None,
            30,
        )?;
        verify(lab, owner, node, source, target, selected)
    })();
    state::write_json_once(
        &directory.join(format!("{token}.outcome.json")),
        &json!({"request_sha256":state::hash_file(&request)?,"passed":result.is_ok(),"proof":result.as_ref().ok(),"error":result.as_ref().err().map(ToString::to_string),"scope":"Alias operation only; failed/ambiguous native requests retain the enclosing bootstrap intent"}),
    )?;
    result
}
/// CRI event delivery can lag the containerd reference. Read-only retries never
/// reinterpret a successful response with the wrong configuration as readiness.
pub fn wait_cri(lab: &Lab, node_id: &str, reference: &str, config_digest: &str) -> Result<Value> {
    let until = Instant::now() + Duration::from_secs(15);
    let mut last = "No native CRI response".to_owned();
    loop {
        lab.runner.check()?;
        let remaining = until.saturating_duration_since(Instant::now()).as_secs();
        if remaining == 0 {
            return Err(format!("CRI image readiness deadline: {last}").into());
        }
        match lab.json(
            "docker",
            &["exec", node_id, "crictl", "inspecti", reference],
            remaining.min(3),
        ) {
            Ok(value) => {
                if value["status"]["id"] != config_digest {
                    return Err(
                        "CRI returned a different/missing image configuration digest".into(),
                    );
                }
                return Ok(value);
            }
            Err(error) => {
                last = error.to_string();
                lab.runner.check()?;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Build a launch-time allow-list from the authenticated OCI ancestry, then
/// intersect it with exact native descriptors and the same CRI configuration.
pub fn runtime_references(
    lab: &Lab,
    owner: &Value,
    node: &str,
    requested: &str,
    selected: &SelectedImage,
    targets: &std::collections::BTreeMap<String, String>,
) -> Result<Value> {
    lab.bind(owner)?;
    lab.owner(false)?;
    let id = node_id(owner, node)?;
    let (repository, digest) = requested
        .split_once('@')
        .ok_or("Requested immutable image reference")?;
    if digest != selected.manifest_digest {
        return Err("Requested image differs from selected runnable manifest".into());
    }
    let mut verified = serde_json::Map::new();
    for (digest, kind) in targets {
        let reference = format!("{repository}@{digest}");
        let Some(target) = lookup(lab, id, &reference)? else {
            if reference == requested {
                return Err("Requested native manifest alias is absent".into());
            }
            continue;
        };
        let allowed_media = match kind.as_str() {
            "manifest" => [
                "application/vnd.oci.image.manifest.v1+json",
                "application/vnd.docker.distribution.manifest.v2+json",
            ],
            "index" => [
                "application/vnd.oci.image.index.v1+json",
                "application/vnd.docker.distribution.manifest.list.v2+json",
            ],
            _ => return Err("Unrecognized authenticated OCI target kind".into()),
        };
        if target.digest != *digest || !allowed_media.contains(&target.media_type.as_str()) {
            return Err("Native runtime reference differs from authenticated OCI ancestor".into());
        }
        let cri = wait_cri(lab, id, &reference, &selected.image_config_digest)?;
        verified.insert(
            reference,
            json!({"kind":kind,"target":target,"cri_configuration_id":cri["status"]["id"]}),
        );
    }
    if !verified.contains_key(requested) {
        return Err("Runtime image proof lacks the requested manifest".into());
    }
    Ok(
        json!({"requested_image":requested,"image_config_digest":selected.image_config_digest,"node":node,"node_id":id,"identities":verified,"scope":"Exact native references intersected with authenticated selected-manifest/index ancestry and same CRI configuration"}),
    )
}

#[cfg(test)]
#[path = "image_alias_tests.rs"]
mod tests;
