use super::*;
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::PathBuf};
const SOURCE: &str = "docker.io/library/local-workload:source";
fn selection() -> SelectedImage {
    SelectedImage {
        manifest_digest: format!("sha256:{}", "f".repeat(64)),
        image_config_digest: format!("sha256:{}", "c".repeat(64)),
        architecture: "arm64".into(),
        os: "linux".into(),
        variant: None,
        platform_docker_id_kind: "manifest".into(),
        original_index_membership: "test fixture".into(),
        verified_metadata: BTreeMap::new(),
    }
}
fn listing(reference: &str, media: &str, digest: &str) -> String {
    format!(
        "REF TYPE DIGEST SIZE PLATFORMS LABELS\n{reference} {media} {digest} 7.4 MiB linux/arm64 -\n"
    )
}
fn fixture() -> Result<(Lab, Value, String, PathBuf)> {
    let root = state::test_directory("image-alias")?;
    let mut lab = crate::cluster::fixture(root)?;
    let node = lab.workers[0].clone();
    let id = "a".repeat(64);
    let selected = selection();
    let target = format!(
        "docker.io/library/local-workload@{}",
        selected.manifest_digest
    );
    let native = json!({"Id":id,"Name":format!("/{node}"),"Image":"sha256:node","Config":{"Labels":{"io.x-k8s.kind.cluster":lab.cluster}},"Mounts":[],"NetworkSettings":{"Ports":{}}});
    fs::write(
        lab.root.join("nodes"),
        format!(
            "{}\n",
            json!({"ID":id,"Names":node,"Labels":format!("io.x-k8s.kind.cluster={}",lab.cluster)})
        ),
    )?;
    fs::write(
        lab.root.join(format!("node-{id}.json")),
        serde_json::to_vec(&json!([native]))?,
    )?;
    let owner = json!({"root":lab.root,"endpoint":lab.endpoint,"cluster":lab.cluster,"context":lab.context,"generation":"original","nodes":{node.clone():crate::cluster::node_identity(&native)},"volumes":{}});
    state::write_json_once(&lab.results.join("native-owner.json"), &owner)?;
    state::write_once(
        &lab.results.join("native-bootstrap-intent.json"),
        b"preserve original bootstrap",
    )?;
    fs::write(lab.root.join("expected-node"), &id)?;
    fs::write(lab.root.join("source-filter"), format!("name=={SOURCE:?}"))?;
    fs::write(lab.root.join("target-filter"), format!("name=={target:?}"))?;
    fs::write(lab.root.join("source-ref"), SOURCE)?;
    fs::write(lab.root.join("target-ref"), &target)?;
    fs::write(
        lab.root.join("source-table"),
        listing(
            SOURCE,
            "application/vnd.oci.image.manifest.v1+json",
            &selected.manifest_digest,
        ),
    )?;
    fs::write(
        lab.root.join("alias-table"),
        "REF TYPE DIGEST SIZE PLATFORMS LABELS\n",
    )?;
    fs::write(
        lab.root.join("after-table"),
        listing(
            &target,
            "application/vnd.oci.image.manifest.v1+json",
            &selected.manifest_digest,
        ),
    )?;
    fs::write(
        lab.root.join("cri-response"),
        serde_json::to_vec(&json!({"status":{"id":selected.image_config_digest}}))?,
    )?;
    let script = lab.root.join("alias-tool");
    fs::write(
        &script,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> alias-calls
if [ "$1" != exec ]; then exec ./native-tool "$@"; fi
[ "$2" = "$(cat expected-node)" ] || exit 21
if [ "$3" = crictl ]; then
 if [ -f cri-transient ]; then rm cri-transient; exit 1; fi
 cat cri-response; exit 0
fi
[ "$3" = ctr ] && [ "$4" = --namespace ] && [ "$5" = k8s.io ] && [ "$6" = images ] || exit 22
case "$7" in
 ls)
  if [ "$8" = "$(cat source-filter)" ]; then cat source-table; elif [ "$8" = "$(cat target-filter)" ]; then cat alias-table; elif [ -f wrapper-filter ] && [ "$8" = "$(cat wrapper-filter)" ]; then cat wrapper-table; else exit 23; fi;;
 tag)
  [ "$#" = 10 ] && [ "$8" = --local ] && [ "$9" = "$(cat source-ref)" ] && [ "${10}" = "$(cat target-ref)" ] || exit 24
  if [ -f race ]; then cat raced-table > alias-table; exit 1; fi
  cat after-table > alias-table; cat target-ref;;
 *) exit 25;;
esac
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    lab.programs.insert("docker".into(), script);
    let root = lab.root.clone();
    Ok((lab, owner, target, root))
}
#[test]
fn missing_manifest_alias_is_created_without_force_on_original_node_id() -> Result<()> {
    let (lab, owner, target, root) = fixture()?;
    let before = state::hash_file(&lab.results.join("native-bootstrap-intent.json"))?;
    let proof = ensure(&lab, &owner, &lab.workers[0], SOURCE, &target, &selection())?;
    assert_eq!(proof["alias"]["digest"], selection().manifest_digest);
    let calls = fs::read_to_string(root.join("alias-calls"))?;
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("images tag"))
            .count(),
        1
    );
    assert!(calls.contains(&format!("exec {} ctr", "a".repeat(64))));
    assert!(!calls.contains("--force"));
    assert_eq!(
        state::hash_file(&lab.results.join("native-bootstrap-intent.json"))?,
        before
    );
    ensure(&lab, &owner, &lab.workers[0], SOURCE, &target, &selection())?;
    assert_eq!(
        fs::read_to_string(root.join("alias-calls"))?
            .lines()
            .filter(|line| line.contains("images tag"))
            .count(),
        1
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
fn wrong_source_or_existing_alias_is_preserved_without_tagging() -> Result<()> {
    for source in [false, true] {
        let (lab, owner, target, root) = fixture()?;
        let path = root.join(if source {
            "source-table"
        } else {
            "alias-table"
        });
        let bad = listing(
            if source { SOURCE } else { &target },
            "application/vnd.oci.image.index.v1+json",
            &format!("sha256:{}", "b".repeat(64)),
        );
        fs::write(&path, &bad)?;
        assert!(ensure(&lab, &owner, &lab.workers[0], SOURCE, &target, &selection()).is_err());
        assert_eq!(fs::read_to_string(&path)?, bad);
        assert!(!fs::read_to_string(root.join("alias-calls"))?.contains("images tag"));
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
#[test]
fn alias_creation_collision_never_force_overwrites_unknown_reference() -> Result<()> {
    let (lab, owner, target, root) = fixture()?;
    let bad = listing(
        &target,
        "application/vnd.oci.image.index.v1+json",
        &format!("sha256:{}", "b".repeat(64)),
    );
    fs::write(root.join("raced-table"), &bad)?;
    fs::write(root.join("race"), b"concurrent creator")?;
    assert!(ensure(&lab, &owner, &lab.workers[0], SOURCE, &target, &selection()).is_err());
    assert_eq!(fs::read_to_string(root.join("alias-table"))?, bad);
    assert!(lab.results.join("native-bootstrap-intent.json").exists());
    let calls = fs::read_to_string(root.join("alias-calls"))?;
    assert!(!calls.contains("--force"));
    assert!(!calls.contains("images rm"));
    assert!(
        fs::read_dir(lab.results.join("native-image-aliases"))?.any(|entry| entry.is_ok_and(
            |entry| entry
                .file_name()
                .to_string_lossy()
                .ends_with(".outcome.json")
        ))
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
fn native_table_schema_and_exact_reference_are_required() -> Result<()> {
    assert!(parse_listing("", SOURCE).is_err());
    assert!(parse_listing("NAME TYPE DIGEST\n", SOURCE).is_err());
    assert!(parse_listing("REF TYPE DIGEST\n", SOURCE)?.is_none());
    let good = listing(
        SOURCE,
        "application/vnd.oci.image.manifest.v1+json",
        &selection().manifest_digest,
    );
    assert!(parse_listing(&good, SOURCE)?.is_some());
    assert!(parse_listing(&good, "different").is_err());
    assert!(
        parse_listing(
            &(good.clone() + good.lines().nth(1).ok_or("row")? + "\n"),
            SOURCE
        )
        .is_err()
    );
    Ok(())
}
#[test]
fn cri_visibility_retries_do_not_accept_wrong_configuration() -> Result<()> {
    let (lab, _, target, root) = fixture()?;
    let id = "a".repeat(64);
    fs::write(root.join("cri-transient"), b"one event lag")?;
    assert_eq!(
        wait_cri(&lab, &id, &target, &selection().image_config_digest)?["status"]["id"],
        selection().image_config_digest
    );
    fs::write(
        root.join("cri-response"),
        b"{\"status\":{\"id\":\"sha256:wrong\"}}",
    )?;
    assert!(wait_cri(&lab, &id, &target, &selection().image_config_digest).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn runtime_indices_require_native_presence_exact_kind_and_matching_config() -> Result<()> {
    let (lab, owner, target, root) = fixture()?;
    let selected = selection();
    ensure(&lab, &owner, &lab.workers[0], SOURCE, &target, &selected)?;
    let index = format!("sha256:{}", "b".repeat(64));
    let wrapper = format!("docker.io/library/local-workload@{index}");
    fs::write(root.join("wrapper-filter"), format!("name=={wrapper:?}"))?;
    fs::write(
        root.join("wrapper-table"),
        listing(&wrapper, "application/vnd.oci.image.index.v1+json", &index),
    )?;
    let candidates = BTreeMap::from([
        (selected.manifest_digest.clone(), "manifest".into()),
        (index.clone(), "index".into()),
    ]);
    let proof = runtime_references(
        &lab,
        &owner,
        &lab.workers[0],
        &target,
        &selected,
        &candidates,
    )?;
    assert_eq!(
        proof["identities"].as_object().ok_or("identities")?.len(),
        2
    );
    assert_eq!(
        proof["identities"][&wrapper]["cri_configuration_id"],
        selected.image_config_digest
    );
    let manifest_only = BTreeMap::from([(selected.manifest_digest.clone(), "manifest".into())]);
    let restricted = runtime_references(
        &lab,
        &owner,
        &lab.workers[0],
        &target,
        &selected,
        &manifest_only,
    )?;
    assert!(restricted["identities"].get(&wrapper).is_none());
    fs::write(
        root.join("wrapper-table"),
        listing(
            &wrapper,
            "application/vnd.oci.image.manifest.v1+json",
            &index,
        ),
    )?;
    assert!(
        runtime_references(
            &lab,
            &owner,
            &lab.workers[0],
            &target,
            &selected,
            &candidates
        )
        .is_err()
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
