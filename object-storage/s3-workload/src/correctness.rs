//! Bounded healthy integration check; failures retain the namespace and evidence.
use crate::{
    Result, load, require, save, sha256,
    workload::{Store, number},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs};

impl Store {
    pub async fn correctness_smoke(&self) -> Result<Value> {
        require(
            number("OBJECTS", 10000, 1, 1_000_000)? == 140
                && number("LARGE_OBJECTS", 128, 1, 1024)? == 1
                && number("CONCURRENCY", 16, 1, 32)? == 4,
            "correctness-smoke requires 140 small objects, one large object and four workers",
        )?;
        require(
            fs::read_dir(&self.root)?.next().is_none(),
            "correctness-smoke requires fresh evidence; existing files are preserved",
        )?;
        self.create().await?;
        let seed = self.seed().await?;
        let cases = self.cases().await?;
        let mut correctness = self.verify(false).await?;
        require(
            correctness["objects_verified"] == 146 && correctness["bytes_verified"] == 37_277_696,
            "bounded fixture count/bytes differ",
        )?;
        correctness["cases"] = cases;
        save(&self.root, "correctness", &correctness)?;
        let publication = crate::publication::inventory(&self.root)?;
        require(
            publication["acknowledged"] == 159
                && publication["rejected"] == 1
                && publication["ambiguous"] == 0,
            "publication outcomes differ from the bounded API contract",
        )?;
        let mut paths = vec![
            "manifest.json".to_owned(),
            "cases-manifest.json".to_owned(),
            "seed.json".to_owned(),
            "correctness.json".to_owned(),
        ];
        for entry in fs::read_dir(self.root.join("publication-history"))? {
            let entry = entry?;
            require(entry.file_type()?.is_file(), "unexpected publication entry")?;
            paths.push(format!(
                "publication-history/{}",
                entry
                    .file_name()
                    .to_str()
                    .ok_or("invalid witness filename")?
            ));
        }
        let before = paths
            .iter()
            .map(|path| Ok((path.clone(), sha256(&self.root.join(path))?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        save(&self.root, "evidence-before-cleanup", &before)?;
        // Cleanup is reached only after the complete independent readback passes.
        let cleanup = self.drop_bucket().await?;
        require(
            cleanup["deleted_objects"] == 146
                && cleanup["aborted_uploads"] == 0
                && cleanup["bucket_deleted"] == true,
            "cleanup result differs from the bounded fixture",
        )?;
        require(
            self.drop_bucket().await?["bucket_already_absent"] == true,
            "bucket absence was not independently confirmed",
        )?;
        for (path, digest) in &before {
            require(
                sha256(&self.root.join(path))? == *digest,
                format!("cleanup changed witness: {path}"),
            )?;
        }
        let persisted: Value = load(&self.root, "cleanup")?.ok_or("cleanup report missing")?;
        require(
            persisted == cleanup,
            "repeated cleanup changed the evidence",
        )?;
        let report = json!({"scope":"healthy local S3 API/readback and evidence-preserving cleanup; no fault or performance qualification", "input":{"small_objects":140,"small_bytes":4096,"large_objects":1,"large_bytes":1048576},"seed":seed,"correctness":correctness,"publication_acknowledgements":159,"expected_rejections":1,"ambiguous_mutations":0,"cleanup":cleanup,"unchanged_witness_files":before.len()});
        save(&self.root, "rust-correctness", &report)?;
        Ok(report)
    }
}
