//! Bounded OCI metadata verification. Native containerd import verifies layer bodies.
//! Docker's opaque ID can identify an index, manifest or legacy configuration;
//! the selected runnable manifest and configuration are distinct identities.
use crate::{Result, state};
use oci_spec::image::{Descriptor, ImageConfiguration, ImageIndex, ImageManifest, OciLayout};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};
const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const DOCKER_INDEX: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_DESCRIPTOR_VISITS: usize = 4096;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SelectedImage {
    pub manifest_digest: String,
    pub image_config_digest: String,
    pub architecture: String,
    pub os: String,
    pub variant: Option<String>,
    pub platform_docker_id_kind: String,
    pub original_index_membership: String,
    pub verified_metadata: BTreeMap<String, String>,
}
struct Candidate {
    selected: SelectedImage,
    ancestors: BTreeSet<String>,
    diff_ids: Vec<String>,
}
struct ArchiveMetadata {
    files: BTreeMap<String, Vec<u8>>,
    used: RefCell<BTreeSet<String>>,
    visits: Cell<usize>,
}
fn sha(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}
fn valid_digest(digest: &str) -> Result<&str> {
    let hex = digest
        .strip_prefix("sha256:")
        .ok_or("OCI requires SHA-256 in this example")?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("Malformed SHA-256 content identity".into());
    }
    Ok(hex)
}
fn index_type(media: &str) -> bool {
    [OCI_INDEX, DOCKER_INDEX].contains(&media)
}
fn manifest_type(media: &str) -> bool {
    [OCI_MANIFEST, DOCKER_MANIFEST].contains(&media)
}
impl ArchiveMetadata {
    fn read(path: &Path) -> Result<Self> {
        state::regular(path)?;
        let mut archive = tar::Archive::new(fs::File::open(path)?);
        let mut files = BTreeMap::new();
        let mut total = 0u64;
        for entry in archive.entries_with_seek()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let name = path.to_str().ok_or("UTF8 OCI archive path")?;
            if name != "index.json" && name != "oci-layout" && !name.starts_with("blobs/sha256/") {
                continue;
            }
            if ["blobs", "blobs/", "blobs/sha256", "blobs/sha256/"].contains(&name)
                && entry.header().entry_type().is_dir()
            {
                continue;
            }
            if let Some(hex) = name.strip_prefix("blobs/sha256/") {
                valid_digest(&format!("sha256:{hex}"))?;
            }
            if !entry.header().entry_type().is_file() {
                return Err("OCI metadata must be regular archive entries".into());
            }
            if entry.size() > MAX_METADATA {
                if name == "index.json" || name == "oci-layout" {
                    return Err("OCI index/layout exceeds metadata budget".into());
                }
                continue;
            }
            total = total
                .checked_add(entry.size())
                .ok_or("OCI metadata size overflow")?;
            if total > 64 * MAX_METADATA {
                return Err("OCI metadata budget exceeded".into());
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            if files.insert(name.to_owned(), bytes).is_some() {
                return Err("Duplicate OCI archive metadata path".into());
            }
        }
        let layout: OciLayout =
            serde_json::from_slice(files.get("oci-layout").ok_or("OCI layout marker absent")?)?;
        if layout.image_layout_version() != "1.0.0" {
            return Err("Unsupported OCI layout version".into());
        }
        Ok(Self {
            files,
            used: RefCell::new(BTreeSet::from(["oci-layout".into(), "index.json".into()])),
            visits: Cell::new(0),
        })
    }
    fn blob(&self, descriptor: &Descriptor) -> Result<&[u8]> {
        if descriptor.data().is_some()
            || descriptor
                .urls()
                .as_ref()
                .is_some_and(|urls| !urls.is_empty())
        {
            return Err(
                "Embedded/external OCI metadata is unsupported; require archive-contained bytes"
                    .into(),
            );
        }
        let digest = descriptor.digest().to_string();
        let hex = valid_digest(&digest)?;
        let path = format!("blobs/sha256/{hex}");
        let key = if self.files.contains_key(&path) {
            path
        } else if self
            .files
            .get("index.json")
            .is_some_and(|bytes| sha(bytes) == digest)
        {
            "index.json".into()
        } else {
            return Err("Selected OCI metadata blob absent/too large".into());
        };
        let bytes = &self.files[&key];
        self.used.borrow_mut().insert(key);
        if bytes.len() as u64 != descriptor.size() || sha(bytes) != digest {
            return Err("OCI descriptor size/content digest mismatch".into());
        }
        Ok(bytes)
    }
    fn walk(
        &self,
        descriptor: &Descriptor,
        arch: &str,
        depth: u8,
        mut ancestors: BTreeSet<String>,
        out: &mut BTreeMap<String, Candidate>,
    ) -> Result<()> {
        // Byte/depth limits alone do not bound a DAG with repeated references.
        // Count every visit across all roots, including the parent-index proof.
        if self.visits.get() >= MAX_DESCRIPTOR_VISITS {
            return Err("OCI descriptor visit budget exceeded".into());
        }
        self.visits.set(self.visits.get() + 1);
        if depth > 8 {
            return Err("OCI index nesting exceeds budget".into());
        }
        // Referrers/attestations are not runnable workloads. Their bodies are not part
        // of this selected-image metadata proof and are never used as image configs.
        if descriptor.artifact_type().is_some() {
            return Ok(());
        }
        if let Some(platform) = descriptor.platform()
            && (platform.os().to_string() != "linux" || platform.architecture().to_string() != arch)
        {
            return Ok(());
        }
        let media = descriptor.media_type().to_string();
        let digest = descriptor.digest().to_string();
        let bytes = self.blob(descriptor)?;
        if index_type(&media) {
            let index: ImageIndex = serde_json::from_slice(bytes)?;
            if index.schema_version() != 2
                || index
                    .media_type()
                    .as_ref()
                    .is_some_and(|m| m.to_string() != media)
            {
                return Err("OCI index schema/media type mismatch".into());
            }
            if index.artifact_type().is_some() {
                return Ok(());
            }
            if !ancestors.insert(digest) {
                return Err("Cyclic OCI metadata graph".into());
            }
            for child in index.manifests() {
                self.walk(child, arch, depth + 1, ancestors.clone(), out)?;
            }
            return Ok(());
        }
        if !manifest_type(&media) {
            return Err("Unsupported runnable OCI descriptor media type".into());
        }
        let manifest: ImageManifest = serde_json::from_slice(bytes)?;
        if manifest.schema_version() != 2
            || manifest
                .media_type()
                .as_ref()
                .is_some_and(|m| m.to_string() != media)
        {
            return Err("OCI manifest schema/media type mismatch".into());
        }
        if manifest.artifact_type().is_some() || manifest.subject().is_some() {
            return Ok(());
        }
        if ![OCI_CONFIG, DOCKER_CONFIG]
            .contains(&manifest.config().media_type().to_string().as_str())
        {
            return Err("Runnable manifest has unsupported/non-image configuration".into());
        }
        let config_bytes = self.blob(manifest.config())?;
        let config: ImageConfiguration = serde_json::from_slice(config_bytes)?;
        if config.os().to_string() != "linux" || config.architecture().to_string() != arch {
            if descriptor.platform().is_some() {
                return Err(
                    "Descriptor platform disagrees with runnable image configuration".into(),
                );
            }
            return Ok(());
        }
        if config.rootfs().typ() != "layers"
            || config.rootfs().diff_ids().len() != manifest.layers().len()
        {
            return Err("OCI configuration rootfs/layer inventory mismatch".into());
        }
        for diff in config.rootfs().diff_ids() {
            valid_digest(diff)?;
        }
        for layer in manifest.layers() {
            valid_digest(layer.digest().as_ref())?;
        }
        let selected = SelectedImage {
            manifest_digest: digest.clone(),
            image_config_digest: manifest.config().digest().to_string(),
            architecture: arch.into(),
            os: "linux".into(),
            variant: config.variant().clone(),
            platform_docker_id_kind: String::new(),
            original_index_membership: String::new(),
            verified_metadata: BTreeMap::new(),
        };
        if let Some(previous) = out.get_mut(&digest) {
            if previous.selected != selected || previous.diff_ids != *config.rootfs().diff_ids() {
                return Err("Conflicting OCI graph references".into());
            }
            previous.ancestors.extend(ancestors);
        } else {
            out.insert(
                digest,
                Candidate {
                    selected,
                    ancestors,
                    diff_ids: config.rootfs().diff_ids().clone(),
                },
            );
        }
        Ok(())
    }
}
fn native_descriptor(inspect: &Value) -> Result<Option<Descriptor>> {
    let id = inspect["Id"].as_str().ok_or("Docker image ID")?;
    valid_digest(id)?;
    if inspect["Descriptor"].is_null() {
        return Ok(None);
    }
    let descriptor: Descriptor = serde_json::from_value(inspect["Descriptor"].clone())?;
    if descriptor.digest().to_string() != id
        || !(manifest_type(descriptor.media_type().as_ref())
            || index_type(descriptor.media_type().as_ref()))
    {
        return Err("Docker target descriptor/ID mismatch or unsupported media type".into());
    }
    Ok(Some(descriptor))
}
fn native_platform(inspect: &Value, arch: &str) -> Result<()> {
    if inspect["Architecture"] != arch
        || inspect["Os"] != "linux"
        || inspect["RootFS"]["Type"] != "layers"
        || !inspect["RootFS"]["Layers"].is_array()
    {
        return Err(
            "Native Docker platform/rootfs does not match requested Linux architecture".into(),
        );
    }
    Ok(())
}
/// `platform_inspect` must be obtained with --platform from the immutable
/// original Docker ID. This is an explicit native-API selection trust boundary
/// when a filtered export omits the parent index; it is recorded, not guessed.
pub fn resolve(
    path: &Path,
    original: &Value,
    platform_inspect: &Value,
    arch: &str,
) -> Result<SelectedImage> {
    let metadata = ArchiveMetadata::read(path)?;
    resolve_metadata(&metadata, original, platform_inspect, arch)
}
fn resolve_metadata(
    metadata: &ArchiveMetadata,
    original: &Value,
    platform_inspect: &Value,
    arch: &str,
) -> Result<SelectedImage> {
    Ok(resolve_chain(metadata, original, platform_inspect, arch)?.0)
}
fn resolve_chain(
    metadata: &ArchiveMetadata,
    original: &Value,
    platform_inspect: &Value,
    arch: &str,
) -> Result<(SelectedImage, BTreeMap<String, String>)> {
    let original_descriptor = native_descriptor(original)?;
    let platform_descriptor = native_descriptor(platform_inspect)?;
    native_platform(original, arch)?;
    native_platform(platform_inspect, arch)?;
    if original["RootFS"] != platform_inspect["RootFS"]
        || original["Variant"] != platform_inspect["Variant"]
    {
        return Err("Native immutable-image/platform inspections disagree".into());
    }
    let index_bytes = metadata.files.get("index.json").ok_or("OCI index absent")?;
    let index: ImageIndex = serde_json::from_slice(index_bytes)?;
    if index.schema_version() != 2
        || index
            .media_type()
            .as_ref()
            .is_some_and(|m| !index_type(m.as_ref()))
    {
        return Err("Unsupported OCI archive index".into());
    }
    let mut candidates = BTreeMap::new();
    let ancestors = BTreeSet::from([sha(index_bytes)]);
    for descriptor in index.manifests() {
        metadata.walk(descriptor, arch, 0, ancestors.clone(), &mut candidates)?;
    }
    let original_id = original["Id"].as_str().ok_or("Original Docker image ID")?;
    let platform_id = platform_inspect["Id"]
        .as_str()
        .ok_or("Platform Docker image ID")?;
    let mut parent_verified = false;
    if let Some(descriptor) = &original_descriptor
        && index_type(descriptor.media_type().as_ref())
        && metadata
            .files
            .contains_key(&format!("blobs/sha256/{}", valid_digest(original_id)?))
    {
        metadata.walk(descriptor, arch, 0, BTreeSet::new(), &mut candidates)?;
        parent_verified = true;
    }
    let mut matching = Vec::new();
    for (_, mut candidate) in candidates {
        let kind = if candidate.selected.manifest_digest == platform_id {
            "manifest"
        } else if candidate.selected.image_config_digest == platform_id {
            "legacy-configuration"
        } else if candidate.ancestors.contains(platform_id) {
            "index"
        } else {
            continue;
        };
        if let Some(descriptor) = &platform_descriptor {
            let media = descriptor.media_type().to_string();
            if manifest_type(&media) && kind != "manifest" || index_type(&media) && kind != "index"
            {
                return Err("Platform Docker target kind disagrees with exported graph".into());
            }
            metadata.blob(descriptor)?;
        }
        let rootfs = serde_json::to_value(&candidate.diff_ids)?;
        if platform_inspect["RootFS"]["Layers"] != rootfs
            || platform_inspect["Variant"].as_str() != candidate.selected.variant.as_deref()
        {
            return Err(
                "Exported image configuration differs from native source rootfs/variant".into(),
            );
        }
        if original_id != platform_id {
            if original_descriptor
                .as_ref()
                .is_none_or(|d| !index_type(d.media_type().as_ref()))
            {
                return Err(
                    "Different native platform target lacks an original index identity".into(),
                );
            }
            if parent_verified && !candidate.ancestors.contains(original_id) {
                return Err(
                    "Selected runnable manifest is not a member of the original index".into(),
                );
            }
            candidate.selected.original_index_membership=if parent_verified{"verified archived parent-index chain"}else{"native --platform inspection of original immutable ID; filtered parent index not in export"}.into();
        } else {
            candidate.selected.original_index_membership =
                "same immutable native target; selected archive chain verified".into();
        }
        candidate.selected.platform_docker_id_kind = kind.into();
        matching.push((candidate.selected, candidate.ancestors));
    }
    if matching.len() != 1 {
        return Err("Exported OCI archive does not uniquely bind the native platform image target/configuration".into());
    }
    let (mut selected, ancestors) = matching.remove(0);
    let mut runtime_targets =
        BTreeMap::from([(selected.manifest_digest.clone(), "manifest".to_owned())]);
    for digest in ancestors {
        runtime_targets.insert(digest, "index".into());
    }
    for key in metadata.used.borrow().iter() {
        selected
            .verified_metadata
            .insert(key.clone(), String::from_utf8(metadata.files[key].clone())?);
    }
    Ok((selected, runtime_targets))
}

/// Revalidate the small retained metadata proof without rereading layer bodies or
/// silently replacing original Docker/source identities from newer build state.
fn retained_runtime_targets(
    selected: &SelectedImage,
    original: &Value,
    platform: &Value,
    arch: &str,
) -> Result<BTreeMap<String, String>> {
    let files = selected
        .verified_metadata
        .iter()
        .map(|(name, text)| (name.clone(), text.as_bytes().to_vec()))
        .collect();
    let metadata = ArchiveMetadata {
        files,
        used: RefCell::new(BTreeSet::from(["oci-layout".into(), "index.json".into()])),
        visits: Cell::new(0),
    };
    let layout: OciLayout = serde_json::from_slice(
        metadata
            .files
            .get("oci-layout")
            .ok_or("Retained OCI layout absent")?,
    )?;
    if layout.image_layout_version() != "1.0.0" {
        return Err("Retained OCI layout version changed".into());
    }
    let (observed, targets) = resolve_chain(&metadata, original, platform, arch)?;
    if observed != *selected {
        return Err("Retained selected OCI chain proof changed".into());
    }
    Ok(targets)
}
pub fn verify_selection(
    selected: &SelectedImage,
    original: &Value,
    platform: &Value,
    arch: &str,
) -> Result<()> {
    retained_runtime_targets(selected, original, platform, arch).map(|_| ())
}
/// Only authenticated index ancestors of this selected manifest are candidates.
/// Native presence, exact repository/target and CRI config must still be checked.
pub fn runtime_targets(
    selected: &SelectedImage,
    original: &Value,
    platform: &Value,
    arch: &str,
) -> Result<BTreeMap<String, String>> {
    retained_runtime_targets(selected, original, platform, arch)
}

#[cfg(test)]
#[path = "oci_image_tests.rs"]
mod tests;
