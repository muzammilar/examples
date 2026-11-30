use super::*;
use serde_json::json;
struct Graph {
    files: BTreeMap<String, Vec<u8>>,
    manifest: Value,
    config_digest: String,
}
impl Graph {
    fn blob(&mut self, body: &Value, media: &str) -> Result<Value> {
        let bytes = serde_json::to_vec(body)?;
        let digest = sha(&bytes);
        self.files.insert(
            format!("blobs/sha256/{}", valid_digest(&digest)?),
            bytes.clone(),
        );
        Ok(json!({"mediaType":media,"digest":digest,"size":bytes.len()}))
    }
    fn new() -> Result<Self> {
        let mut graph = Self {
            files: BTreeMap::new(),
            manifest: Value::Null,
            config_digest: String::new(),
        };
        let cfg=graph.blob(&json!({"architecture":"arm64","os":"linux","config":{"Cmd":["source"]},"rootfs":{"type":"layers","diff_ids":[]}}),OCI_CONFIG)?;
        graph.config_digest = cfg["digest"].as_str().ok_or("config")?.into();
        graph.manifest = graph.blob(
            &json!({"schemaVersion":2,"mediaType":OCI_MANIFEST,"config":cfg,"layers":[]}),
            OCI_MANIFEST,
        )?;
        graph.files.insert(
            "oci-layout".into(),
            br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec(),
        );
        Ok(graph)
    }
    fn root(&mut self, descriptors: Vec<Value>) -> Result<()> {
        self.files.insert(
            "index.json".into(),
            serde_json::to_vec(
                &json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":descriptors}),
            )?,
        );
        Ok(())
    }
    fn native(&self, descriptor: Option<&Value>, id: &str) -> Value {
        let mut value = json!({"Id":id,"Architecture":"arm64","Os":"linux","RootFS":{"Type":"layers","Layers":[]}});
        if let Some(descriptor) = descriptor {
            value["Descriptor"] = descriptor.clone();
        }
        value
    }
    fn attestation(&mut self) -> Result<Value> {
        let cfg = self.blob(&json!({}), "application/vnd.oci.empty.v1+json")?;
        let mut descriptor=self.blob(&json!({"schemaVersion":2,"mediaType":OCI_MANIFEST,"artifactType":"application/vnd.docker.attestation.manifest.v1+json","config":cfg,"layers":[]}),OCI_MANIFEST)?;
        descriptor["artifactType"] = "application/vnd.docker.attestation.manifest.v1+json".into();
        Ok(descriptor)
    }
    fn write(&self, root: &Path) -> Result<std::path::PathBuf> {
        let path = root.join("image.tar");
        let mut archive = tar::Builder::new(fs::File::create(&path)?);
        for (name, bytes) in &self.files {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes.as_slice())?;
        }
        archive.finish()?;
        Ok(path)
    }
}
#[test]
fn native_manifest_identity_is_distinct_from_image_config_including_built_images() -> Result<()> {
    let root = state::test_directory("oci-manifest")?;
    let mut graph = Graph::new()?;
    let artifact = graph.attestation()?;
    graph.root(vec![graph.manifest.clone(), artifact])?;
    let manifest_id = graph.manifest["digest"].as_str().ok_or("manifest")?;
    let native = graph.native(Some(&graph.manifest), manifest_id);
    let selected = resolve(&graph.write(&root)?, &native, &native, "arm64")?;
    assert_eq!(selected.manifest_digest, manifest_id);
    assert_eq!(selected.image_config_digest, graph.config_digest);
    assert_ne!(selected.manifest_digest, selected.image_config_digest);
    assert_eq!(selected.platform_docker_id_kind, "manifest");
    verify_selection(&selected, &native, &native, "arm64")?;
    let mut changed = selected.clone();
    changed.image_config_digest = format!("sha256:{}", "f".repeat(64));
    assert!(verify_selection(&changed, &native, &native, "arm64").is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
fn native_index_identity_and_filtered_platform_selection_are_explicit() -> Result<()> {
    for filtered in [false, true] {
        let root = state::test_directory("oci-index")?;
        let mut graph = Graph::new()?;
        let index = graph.blob(
            &json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[graph.manifest]}),
            OCI_INDEX,
        )?;
        let original = graph.native(Some(&index), index["digest"].as_str().ok_or("index")?);
        let platform = graph.native(
            Some(&graph.manifest),
            graph.manifest["digest"].as_str().ok_or("manifest")?,
        );
        if filtered {
            graph.files.remove(&format!(
                "blobs/sha256/{}",
                valid_digest(index["digest"].as_str().ok_or("index")?)?
            ));
            graph.root(vec![graph.manifest.clone()])?;
        } else {
            graph.root(vec![index])?;
        }
        let selected = resolve(&graph.write(&root)?, &original, &platform, "arm64")?;
        assert_eq!(selected.image_config_digest, graph.config_digest);
        assert!(selected.original_index_membership.contains(if filtered {
            "filtered parent index"
        } else {
            "verified archived parent-index"
        }));
        verify_selection(&selected, &original, &platform, "arm64")?;
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
#[test]
fn platform_inspection_that_still_returns_an_index_and_legacy_config_ids_work() -> Result<()> {
    for legacy in [false, true] {
        let root = state::test_directory("oci-identity-kind")?;
        let mut graph = Graph::new()?;
        let native = if legacy {
            graph.root(vec![graph.manifest.clone()])?;
            graph.native(None, &graph.config_digest)
        } else {
            let index = graph.blob(
                &json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[graph.manifest]}),
                OCI_INDEX,
            )?;
            graph.root(vec![index.clone()])?;
            graph.native(Some(&index), index["digest"].as_str().ok_or("index")?)
        };
        let selected = resolve(&graph.write(&root)?, &native, &native, "arm64")?;
        assert_eq!(
            selected.platform_docker_id_kind,
            if legacy {
                "legacy-configuration"
            } else {
                "index"
            }
        );
        assert_eq!(selected.image_config_digest, graph.config_digest);
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
#[test]
fn wrong_platform_descriptor_unknown_id_attestation_target_and_tampered_config_fail() -> Result<()>
{
    for mode in [
        "platform",
        "descriptor",
        "unknown-id",
        "attestation",
        "config-bytes",
        "config-size",
        "embedded-metadata",
        "external-metadata",
        "unknown-media",
    ] {
        let root = state::test_directory("oci-negative")?;
        let mut graph = Graph::new()?;
        let mut target = graph.manifest.clone();
        let mut native = graph.native(Some(&target), target["digest"].as_str().ok_or("manifest")?);
        match mode {
            "platform" => native["Architecture"] = "amd64".into(),
            "descriptor" => {
                native["Descriptor"]["digest"] = format!("sha256:{}", "f".repeat(64)).into()
            }
            "unknown-id" => {
                native.as_object_mut().ok_or("native")?.remove("Descriptor");
                native["Id"] = format!("sha256:{}", "f".repeat(64)).into();
            }
            "attestation" => {
                target = graph.attestation()?;
                native = graph.native(Some(&target), target["digest"].as_str().ok_or("artifact")?);
            }
            "config-bytes" => {
                let bytes = graph
                    .files
                    .get_mut(&format!(
                        "blobs/sha256/{}",
                        valid_digest(&graph.config_digest)?
                    ))
                    .ok_or("config bytes")?;
                bytes.push(b' ');
            }
            "config-size" => {
                let bytes = &graph.files[&format!(
                    "blobs/sha256/{}",
                    valid_digest(target["digest"].as_str().ok_or("manifest")?)?
                )];
                let mut manifest: Value = serde_json::from_slice(bytes)?;
                manifest["config"]["size"] = 0.into();
                target = graph.blob(&manifest, OCI_MANIFEST)?;
                native = graph.native(Some(&target), target["digest"].as_str().ok_or("manifest")?);
            }
            "embedded-metadata" | "external-metadata" => {
                let bytes = &graph.files[&format!(
                    "blobs/sha256/{}",
                    valid_digest(target["digest"].as_str().ok_or("manifest")?)?
                )];
                let mut manifest: Value = serde_json::from_slice(bytes)?;
                if mode == "embedded-metadata" {
                    manifest["config"]["data"] = "unverified-data".into();
                } else {
                    manifest["config"]["urls"] = json!(["https://unexpected.invalid/config"]);
                }
                target = graph.blob(&manifest, OCI_MANIFEST)?;
                native = graph.native(Some(&target), target["digest"].as_str().ok_or("manifest")?);
            }
            _ => {
                target["mediaType"] = "application/unknown-runnable".into();
                native["Descriptor"] = target.clone();
            }
        }
        graph.root(vec![target])?;
        assert!(
            resolve(&graph.write(&root)?, &native, &native, "arm64").is_err(),
            "{mode}"
        );
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
#[test]
fn unknown_artifact_is_ignored_but_runnable_candidates_cannot_be_ambiguous() -> Result<()> {
    let root = state::test_directory("oci-ambiguity")?;
    let mut graph = Graph::new()?;
    let mut second: Value = serde_json::from_slice(
        &graph.files[&format!(
            "blobs/sha256/{}",
            valid_digest(graph.manifest["digest"].as_str().ok_or("manifest")?)?
        )],
    )?;
    second["annotations"] = json!({"different":"encoding"});
    let second = graph.blob(&second, OCI_MANIFEST)?;
    graph.root(vec![graph.manifest.clone(), second])?;
    let legacy = graph.native(None, &graph.config_digest);
    assert!(resolve(&graph.write(&root)?, &legacy, &legacy, "arm64").is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
fn descriptor_platform_and_native_rootfs_must_agree() -> Result<()> {
    let root = state::test_directory("oci-platform-claims")?;
    let mut graph = Graph::new()?;
    let native = graph.native(
        Some(&graph.manifest),
        graph.manifest["digest"].as_str().ok_or("manifest")?,
    );
    let mut descriptor = graph.manifest.clone();
    descriptor["platform"] = json!({"architecture":"amd64","os":"linux"});
    graph.root(vec![descriptor])?;
    assert!(resolve(&graph.write(&root)?, &native, &native, "arm64").is_err());
    graph.root(vec![graph.manifest.clone()])?;
    let mut wrong = native.clone();
    wrong["RootFS"]["Layers"] = json!([format!("sha256:{}", "f".repeat(64))]);
    assert!(resolve(&graph.write(&root)?, &wrong, &wrong, "arm64").is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
#[test]
#[ignore = "Opt-in retained failure proof: bounded seek/read of OCI metadata; no layer body hashing or native calls"]
fn retained_kafka_export_resolves_native_manifest_and_config_distinctly() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("Example root")?;
    let repo = root
        .parent()
        .and_then(Path::parent)
        .ok_or("Repository root")?;
    let path = root.join(".build/image-1795993575602557000-98194-33.tar");
    let original: Value =
        state::read_json(&repo.join(".build/migration/pinot-kafka-image-inspect.json"))?;
    let platform: Value =
        state::read_json(&repo.join(".build/migration/pinot-kafka-platform-inspect.json"))?;
    let selected = resolve(&path, &original, &platform[0], "arm64")?;
    assert_eq!(
        selected.manifest_digest,
        "sha256:46381c24a695b004d4f0a3a1ca7e5f5de20b3e406b95ab31c05d33327f21339e"
    );
    assert_eq!(
        selected.image_config_digest,
        "sha256:c141d1403eaab57f2415f67b0406c86ecfc1d52c1949ac8853fd51da0b5faa5e"
    );
    verify_selection(&selected, &original, &platform[0], "arm64")?;
    println!(
        "Retained Kafka metadata verified: {} -> {}",
        selected.manifest_digest, selected.image_config_digest
    );
    Ok(())
}

#[test]
fn repeated_authenticated_dag_children_hit_total_visit_budget() -> Result<()> {
    let root = state::test_directory("oci-visit-budget")?;
    let mut graph = Graph::new()?;
    let mut target = graph.manifest.clone();
    // Six tiny authenticated indexes expand into a million visits without a
    // total budget; every reference remains within the existing byte/depth caps.
    for _ in 0..6 {
        target = graph.blob(
            &json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":vec![target;10]}),
            OCI_INDEX,
        )?;
    }
    graph.root(vec![target.clone()])?;
    assert!(graph.files.values().map(Vec::len).sum::<usize>() < 20000);
    let original = graph.native(Some(&target), target["digest"].as_str().ok_or("index")?);
    let platform = graph.native(
        Some(&graph.manifest),
        graph.manifest["digest"].as_str().ok_or("manifest")?,
    );
    let archive = graph.write(&root)?;
    let metadata = ArchiveMetadata::read(&archive)?;
    let started = std::time::Instant::now();
    let error = resolve_metadata(&metadata, &original, &platform, "arm64")
        .expect_err("Repeated DAG must not exceed the traversal budget");
    assert!(error.to_string().contains("descriptor visit budget"));
    assert_eq!(metadata.visits.get(), MAX_DESCRIPTOR_VISITS);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "bounded metadata traversal did not fail promptly"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn runtime_indices_are_only_authenticated_ancestors_of_selected_manifest() -> Result<()> {
    let root = state::test_directory("oci-runtime-index")?;
    let mut graph = Graph::new()?;
    let artifact = graph.attestation()?;
    graph.root(vec![graph.manifest.clone(), artifact.clone()])?;
    let wrapper = sha(&graph.files["index.json"]);
    let native = graph.native(
        Some(&graph.manifest),
        graph.manifest["digest"].as_str().ok_or("manifest")?,
    );
    let selected = resolve(&graph.write(&root)?, &native, &native, "arm64")?;
    let targets = runtime_targets(&selected, &native, &native, "arm64")?;
    assert_eq!(targets.get(&wrapper).map(String::as_str), Some("index"));
    assert_eq!(
        targets.get(&selected.manifest_digest).map(String::as_str),
        Some("manifest")
    );
    assert!(!targets.contains_key(&selected.image_config_digest));
    assert!(!targets.contains_key(artifact["digest"].as_str().ok_or("artifact")?));
    assert_eq!(targets.len(), 2);
    let mut corrupted = selected.clone();
    corrupted
        .verified_metadata
        .get_mut("index.json")
        .ok_or("wrapper")?
        .push_str("not-json");
    assert!(runtime_targets(&corrupted, &native, &native, "arm64").is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
#[ignore = "Opt-in retained native launch diagnostic: small original import/probe JSON only, no native calls"]
fn retained_import_proofs_admit_only_the_observed_authenticated_runtime_index() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("Example root")?;
    let repo = root
        .parent()
        .and_then(Path::parent)
        .ok_or("Repository root")?;
    let path = root.join("results/native-imports.json");
    let before = state::hash_file(&path)?;
    let imports: Value = state::read_json(&path)?;
    for record in imports
        .as_object()
        .ok_or("Retained image records")?
        .values()
    {
        let selected: SelectedImage = serde_json::from_value(record["oci_selection"].clone())?;
        let targets = runtime_targets(
            &selected,
            &record["docker_inspect"],
            &record["platform_docker_inspect"],
            &selected.architecture,
        )?;
        assert_eq!(
            targets.get(&selected.manifest_digest).map(String::as_str),
            Some("manifest")
        );
        assert!(!targets.contains_key(&selected.image_config_digest));
    }
    let selected: SelectedImage =
        serde_json::from_value(imports["workload"]["oci_selection"].clone())?;
    let targets = runtime_targets(
        &selected,
        &imports["workload"]["docker_inspect"],
        &imports["workload"]["platform_docker_inspect"],
        &selected.architecture,
    )?;
    let pod: Value =
        state::read_json(&repo.join(".build/migration/pinot-source-probe-result.json"))?;
    let cri: Value =
        state::read_json(&repo.join(".build/migration/pinot-source-probe-cri-container.json"))?;
    let reported = pod["status"]["containerStatuses"][0]["imageID"]
        .as_str()
        .ok_or("Observed Kubernetes runtime image")?;
    let (repository, digest) = reported
        .split_once('@')
        .ok_or("Observed runtime reference")?;
    assert_eq!(
        repository,
        imports["workload"]["reference"]
            .as_str()
            .ok_or("Requested reference")?
            .split_once('@')
            .ok_or("Requested manifest")?
            .0
    );
    assert_eq!(targets.get(digest).map(String::as_str), Some("index"));
    assert_eq!(
        digest,
        sha(selected
            .verified_metadata
            .get("index.json")
            .ok_or("Authenticated wrapper bytes")?
            .as_bytes())
    );
    assert_eq!(cri["status"]["imageId"], selected.image_config_digest);
    assert_eq!(state::hash_file(&path)?, before);
    println!(
        "Retained native proof: requested {} ; runtime {} ; configuration {}",
        selected.manifest_digest, digest, selected.image_config_digest
    );
    Ok(())
}
