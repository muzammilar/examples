//! SDK-backed S3 byte/ACK contract. Mutations are issued once; errors are ambiguous.
use crate::{Record, Result, archive_oracles, expected, load, publication::Journal, require, save};
use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, retry::RetryConfig, timeout::TimeoutConfig,
    },
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart, Delete, ObjectIdentifier},
};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sha3::digest::{ExtendableOutput, Update, XofReader};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const BUCKET: &str = "lab-objects";
pub fn number(name: &str, default: usize, low: usize, high: usize) -> Result<usize> {
    let n = std::env::var(name)
        .map(|s| s.parse())
        .unwrap_or(Ok(default))?;
    require(
        (low..=high).contains(&n),
        format!("{name} must be {low}..{high}"),
    )?;
    Ok(n)
}
pub fn body(key: &str, size: usize, version: u64) -> Vec<u8> {
    let mut digest = sha3::Shake256::default();
    Update::update(&mut digest, format!("20261115:{key}:{version}").as_bytes());
    let mut bytes = vec![0; size];
    digest.finalize_xof().read(&mut bytes);
    bytes
}
pub fn record(key: &str, data: &[u8], version: u64) -> Record {
    Record {
        key: key.into(),
        size: data.len() as u64,
        sha256: format!("{:x}", Sha256::digest(data)),
        version,
        extra: BTreeMap::new(),
    }
}
pub fn md5(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(md5::Md5::digest(data))
}
pub fn local_endpoint(endpoint: &str) -> Result<()> {
    require(
        [
            "http://s3:9000",
            "http://garage0:3900",
            "http://s3api0:8333",
        ]
        .contains(&endpoint),
        "refusing unexpected S3 endpoint",
    )
}
pub fn sdk_config(endpoint: &str) -> Result<aws_sdk_s3::Config> {
    local_endpoint(endpoint)?;
    require(
        std::env::var_os("BUCKET").is_none_or(|value| value == BUCKET),
        "refusing non-example bucket",
    )?;
    // Construct directly; never call aws_config or its discovery/provider chain.
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::v2026_11_17())
        .endpoint_url(endpoint)
        // The explicit HTTP-only native connector has proxies disabled. Avoid
        // the SDK default connector, which can discover HTTP(S)_PROXY variables.
        .http_client(
            aws_smithy_http_client::Builder::new()
                .pool_max_idle_per_host(32)
                .build_http(),
        )
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(
            "GK0123456789abcdef01234567",
            "local-only-object-storage-secret-key",
            None,
            None,
            "isolated-object-storage-lab",
        ))
        .force_path_style(true)
        .retry_config(RetryConfig::standard().with_max_attempts(1))
        .timeout_config(
            TimeoutConfig::builder()
                .connect_timeout(Duration::from_secs(3))
                .read_timeout(Duration::from_secs(15))
                // The connector's read timeout ends at response headers.
                // Bound request execution and XML/error parsing as well; GET
                // streaming bodies retain their separate absolute deadline.
                .operation_timeout(Duration::from_secs(15))
                .build(),
        )
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Ok(config)
}
/// Ranged GETs must retain the original explicit HTTP 206 check. The normal
/// generated output exposes Content-Range but does not expose the HTTP status.
#[derive(Debug)]
struct RangeStatus;
impl aws_smithy_runtime_api::client::interceptors::Intercept for RangeStatus {
    fn name(&self) -> &'static str {
        "RangeStatus"
    }
    fn read_before_deserialization(
        &self,
        context: &aws_smithy_runtime_api::client::interceptors::context::BeforeDeserializationInterceptorContextRef<'_>,
        _: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        _: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<()> {
        require(
            context.response().status().as_u16() == 206,
            "range status mismatch",
        )
    }
}
async fn read_range(
    mut response: aws_sdk_s3::operation::get_object::GetObjectOutput,
    expected: &[u8],
    deadline: Duration,
) -> Result<()> {
    require(expected.len() == 100, "invalid range oracle length")?;
    if let Some(length) = response.content_length() {
        require(length == 100, "range length mismatch")?;
    }
    tokio::time::timeout(deadline, async {
        let mut bytes = [0u8; 100];
        let mut size = 0usize;
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk?;
            let end = size.checked_add(chunk.len()).ok_or("range size overflow")?;
            require(end <= bytes.len(), "oversized range body")?;
            bytes[size..end].copy_from_slice(&chunk);
            size = end;
        }
        require(size == 100 && bytes == expected, "range body mismatch")
    })
    .await
    .map_err(|_| "range total body deadline exceeded")?
}
async fn read_object(
    mut response: aws_sdk_s3::operation::get_object::GetObjectOutput,
    expected: &Record,
    deadline: Duration,
) -> Result<u64> {
    if let Some(length) = response.content_length() {
        verify_object(
            u64::try_from(length).ok() == Some(expected.size),
            expected,
            "body size/checksum mismatch",
        )?;
    }
    let metadata = response.metadata().cloned().unwrap_or_default();
    verify_object(
        metadata.get("sha256") == Some(&expected.sha256)
            && metadata.get("version") == Some(&expected.version.to_string()),
        expected,
        "metadata/version mismatch",
    )?;
    let expires = tokio::time::Instant::now() + deadline;
    tokio::time::timeout_at(expires, async {
        let mut digest = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = response.body.next().await {
            require(
                tokio::time::Instant::now() < expires,
                "GET total body deadline exceeded",
            )?;
            let chunk = chunk?;
            let next = size
                .checked_add(chunk.len() as u64)
                .ok_or("object size overflow")?;
            verify_object(
                next <= expected.size,
                expected,
                "body exceeds witnessed size",
            )?;
            Digest::update(&mut digest, &chunk);
            size = next;
        }
        require(
            tokio::time::Instant::now() < expires,
            "GET total body deadline exceeded",
        )?;
        verify_object(
            size == expected.size && format!("{:x}", digest.finalize()) == expected.sha256,
            expected,
            "body size/checksum mismatch",
        )?;
        Ok(size)
    })
    .await
    .map_err(|_| "GET total body deadline exceeded")?
}

#[derive(Debug)]
pub(crate) struct ObjectMismatch {
    problem: &'static str,
    key: String,
}

impl std::fmt::Display for ObjectMismatch {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(output, "{}: {}", self.problem, self.key)
    }
}

impl std::error::Error for ObjectMismatch {}

fn verify_object(matches: bool, expected: &Record, problem: &'static str) -> Result<()> {
    if matches {
        Ok(())
    } else {
        Err(ObjectMismatch {
            problem,
            key: expected.key.clone(),
        }
        .into())
    }
}

#[derive(Clone)]
pub struct Store {
    pub s3: Client,
    pub root: PathBuf,
}
impl Store {
    pub fn new(root: &Path) -> Result<Self> {
        let endpoint = std::env::var("S3_ENDPOINT")?;
        Ok(Self {
            s3: Client::from_conf(sdk_config(&endpoint)?),
            root: root.into(),
        })
    }
    pub async fn put(&self, key: &str, data: Vec<u8>, version: u64) -> Result<Record> {
        let value = record(key, &data, version);
        self.s3
            .put_object()
            .bucket(BUCKET)
            .key(key)
            .content_md5(md5(&data))
            .metadata("sha256", &value.sha256)
            .metadata("version", version.to_string())
            .body(ByteStream::from(data))
            .send()
            .await?;
        Ok(value)
    }
    async fn publish_put(
        &self,
        journal: &Journal,
        key: &str,
        data: Vec<u8>,
        version: u64,
    ) -> Result<Record> {
        let value = record(key, &data, version);
        let id = journal.attempt("put", json!({"object":value}))?;
        let result = self.put(key, data, version).await;
        journal.outcome(&id, &result, json!({"object":value}))?;
        result
    }
    pub async fn get(&self, expected: &Record) -> Result<u64> {
        let response = self
            .s3
            .get_object()
            .bucket(BUCKET)
            .key(&expected.key)
            .send()
            .await?;
        read_object(response, expected, Duration::from_secs(15)).await
    }
    pub async fn missing(&self, key: &str) -> Result<()> {
        match self.s3.head_object().bucket(BUCKET).key(key).send().await {
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 404) =>
            {
                Ok(())
            }
            Err(error) => Err(error.into()),
            Ok(_) => Err(format!("object should be absent: {key}").into()),
        }
    }
    pub async fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        let mut token = None;
        let mut seen = BTreeSet::new();
        let mut keys = Vec::new();
        loop {
            let response = self
                .s3
                .list_objects_v2()
                .bucket(BUCKET)
                .prefix(prefix)
                .max_keys(137)
                .set_continuation_token(token)
                .send()
                .await?;
            for object in response.contents() {
                keys.push(object.key().ok_or("listing object lacks key")?.into());
            }
            if response.is_truncated() != Some(true) {
                break;
            }
            let next = response
                .next_continuation_token()
                .filter(|s| !s.is_empty())
                .ok_or("missing listing continuation token")?
                .to_owned();
            require(
                seen.insert(next.clone()),
                "repeated listing continuation token",
            )?;
            token = Some(next);
        }
        Ok(keys)
    }
    pub async fn confirm_absent(&self) -> Result<Value> {
        match self.s3.head_bucket().bucket(BUCKET).send().await {
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 404) =>
            {
                Ok(json!({"bucket_absent":true}))
            }
            Err(error) => Err(error.into()),
            Ok(_) => Err("example bucket is still present".into()),
        }
    }
    pub async fn create(&self) -> Result<()> {
        match self.s3.head_bucket().bucket(BUCKET).send().await {
            Ok(_) => Ok(()),
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 404) =>
            {
                self.s3.create_bucket().bucket(BUCKET).send().await?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
    pub async fn seed(&self) -> Result<Value> {
        self.s3.head_bucket().bucket(BUCKET).send().await?;
        require(
            self.keys("").await?.is_empty(),
            "example namespace already contains data; use the full clean lifecycle",
        )?;
        archive_oracles(&self.root, &[])?;
        let small = number("OBJECTS", 10000, 1, 1_000_000)?;
        let large = number("LARGE_OBJECTS", 128, 1, 1024)?;
        let concurrency = number("CONCURRENCY", 16, 1, 32)?;
        let entries = (0..small)
            .map(|i| (format!("data/small/{i:08}"), 4096))
            .chain((0..large).map(|i| (format!("data/large/{i:08}"), 1024 * 1024)));
        self.seed_entries(entries, concurrency).await
    }
    async fn seed_entries(
        &self,
        entries: impl IntoIterator<Item = (String, usize)>,
        concurrency: usize,
    ) -> Result<Value> {
        let journal = Journal::create(&self.root, "seed")?;
        let started = Instant::now();
        let mut jobs = tokio::task::JoinSet::new();
        let mut values = Vec::new();
        let mut failure = None;
        for (key, size) in entries {
            if jobs.len() >= concurrency {
                match jobs.join_next().await.ok_or("missing seed job")? {
                    Ok(Ok(value)) => values.push(value),
                    Ok(Err(error)) => {
                        failure = Some(error);
                        break;
                    }
                    Err(error) => {
                        failure = Some(error.into());
                        break;
                    }
                }
            }
            let store = self.clone();
            let journal = journal.clone();
            jobs.spawn(async move {
                let data = body(&key, size, 0);
                let value = store.publish_put(&journal, &key, data, 0).await?;
                store.get(&value).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(value)
            });
        }
        // A failing worker stops new admission, but never cancels already issued
        // mutations. Every worker records its result before read verification.
        while let Some(result) = jobs.join_next().await {
            match result {
                Ok(Ok(value)) => values.push(value),
                Ok(Err(error)) => {
                    failure.get_or_insert(error);
                }
                Err(error) => {
                    failure.get_or_insert(error.into());
                }
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        // Keep the original seed order: all 4 KiB keys, then the 1 MiB keys.
        // Probe and churn consume this manifest in order.
        values.sort_by(|a, b| a.size.cmp(&b.size).then(a.key.cmp(&b.key)));
        journal.bind_manifest(&mut values)?;
        save(&self.root, "manifest", &values)?;
        let report = json!({"objects": values.len(), "bytes": values.iter().map(|v| v.size).sum::<u64>(), "seconds": started.elapsed().as_secs_f64()});
        save(&self.root, "seed", &report)?;
        journal.complete(&self.root, "manifest")?;
        Ok(report)
    }
    pub async fn verify(&self, fault: bool) -> Result<Value> {
        let (expected, required) = expected(&self.root, fault)?;
        let mut seen = BTreeSet::new();
        for key in self.keys("").await? {
            require(
                expected.contains_key(&key) && seen.insert(key.clone()),
                format!("unexpected/duplicate key: {key}"),
            )?;
        }
        require(
            required.is_subset(&seen),
            format!(
                "missing {} acknowledged keys",
                required.difference(&seen).count()
            ),
        )?;
        let mut jobs = tokio::task::JoinSet::new();
        let mut bytes = 0;
        for key in &seen {
            if jobs.len() >= 16 {
                bytes += jobs.join_next().await.ok_or("missing read job")???;
            }
            let value = expected[key].clone();
            let store = self.clone();
            jobs.spawn(async move { store.get(&value).await });
        }
        while let Some(result) = jobs.join_next().await {
            bytes += result??;
        }
        Ok(
            json!({"objects_verified": seen.len(), "bytes_verified": bytes, "missing_acknowledged_keys": 0, "corrupt_objects": 0, "stale_versions": 0, "extra_or_duplicate_keys": 0}),
        )
    }
    pub async fn cases(&self) -> Result<Value> {
        let journal = Journal::create(&self.root, "cases")?;
        let mut values = Vec::new();
        for (key, size) in [("cases/unicode/café + %.bin", 4096), ("cases/empty", 0)] {
            let value = self
                .publish_put(&journal, key, body(key, size, 0), 0)
                .await?;
            self.get(&value).await?;
            values.push(value);
        }
        let key = "cases/overwrite";
        let mut value = record(key, &[], 0);
        for version in 0..4 {
            value = self
                .publish_put(&journal, key, body(key, 1024 * 1024, version), version)
                .await?;
            for _ in 0..3 {
                self.get(&value).await?;
            }
        }
        let head = self.s3.head_object().bucket(BUCKET).key(key).send().await?;
        require(
            head.content_length() == Some(value.size as i64),
            "HEAD size mismatch",
        )?;
        let range = self
            .s3
            .get_object()
            .bucket(BUCKET)
            .key(key)
            .range("bytes=100-199")
            .customize()
            .interceptor(RangeStatus)
            .send()
            .await?;
        require(
            range.content_range() == Some("bytes 100-199/1048576"),
            "range response mismatch",
        )?;
        read_range(
            range,
            &body(key, value.size as usize, value.version)[100..200],
            Duration::from_secs(15),
        )
        .await?;
        values.push(value.clone());
        let mut copy = value;
        copy.key = "cases/copy".into();
        let id = journal.attempt("copy", json!({"object":copy,"source":key}))?;
        let result = self
            .s3
            .copy_object()
            .bucket(BUCKET)
            .key(&copy.key)
            .copy_source(format!("{BUCKET}/{key}"))
            .send()
            .await;
        journal.outcome(&id, &result, json!({"object":copy}))?;
        result?;
        self.get(&copy).await?;
        values.push(copy);
        let key = "cases/multipart";
        let data = body(key, 32 * 1024 * 1024, 0);
        let value = record(key, &data, 0);
        let upload = journal
            .observe(
                "create_multipart_upload",
                json!({"object":value}),
                self.s3
                    .create_multipart_upload()
                    .bucket(BUCKET)
                    .key(key)
                    .metadata("sha256", &value.sha256)
                    .metadata("version", "0")
                    .send(),
                |response| json!({"upload_id":response.upload_id()}),
            )
            .await?
            .upload_id
            .ok_or("missing multipart upload ID")?;
        let mut parts = Vec::new();
        for (index, part) in data.chunks(8 * 1024 * 1024).enumerate() {
            let response = journal.observe("upload_part", json!({"key":key,"upload_id":upload,"part_number":index+1,"part":record(key,part,0)}), self.s3.upload_part().bucket(BUCKET).key(key).upload_id(&upload).part_number(index as i32 + 1).content_md5(md5(part)).body(ByteStream::from(part.to_vec())).send(), |response| json!({"etag":response.e_tag()})).await?;
            parts.push(
                CompletedPart::builder()
                    .part_number(index as i32 + 1)
                    .e_tag(response.e_tag.ok_or("missing part ETag")?)
                    .build(),
            );
        }
        let listed = self
            .s3
            .list_parts()
            .bucket(BUCKET)
            .key(key)
            .upload_id(&upload)
            .send()
            .await?;
        require(
            listed
                .parts()
                .iter()
                .map(|p| p.part_number())
                .collect::<Vec<_>>()
                == vec![Some(1), Some(2), Some(3), Some(4)],
            "multipart listing mismatch",
        )?;
        journal
            .observe(
                "complete_multipart_upload",
                json!({"object":value,"upload_id":upload}),
                self.s3
                    .complete_multipart_upload()
                    .bucket(BUCKET)
                    .key(key)
                    .upload_id(&upload)
                    .multipart_upload(
                        CompletedMultipartUpload::builder()
                            .set_parts(Some(parts))
                            .build(),
                    )
                    .send(),
                |response| json!({"etag":response.e_tag()}),
            )
            .await?;
        self.get(&value).await?;
        values.push(value);
        let key = "cases/abort";
        let upload = journal
            .observe(
                "create_multipart_upload",
                json!({"key":key}),
                self.s3
                    .create_multipart_upload()
                    .bucket(BUCKET)
                    .key(key)
                    .send(),
                |response| json!({"upload_id":response.upload_id()}),
            )
            .await?
            .upload_id
            .ok_or("missing abort upload ID")?;
        let part = &data[..8 * 1024 * 1024];
        journal
            .observe(
                "upload_part",
                json!({"key":key,"upload_id":upload,"part_number":1,"part":record(key,part,0)}),
                self.s3
                    .upload_part()
                    .bucket(BUCKET)
                    .key(key)
                    .upload_id(&upload)
                    .part_number(1)
                    .body(ByteStream::from(part.to_vec()))
                    .send(),
                |response| json!({"etag":response.e_tag()}),
            )
            .await?;
        journal
            .observe(
                "abort_multipart_upload",
                json!({"key":key,"upload_id":upload}),
                self.s3
                    .abort_multipart_upload()
                    .bucket(BUCKET)
                    .key(key)
                    .upload_id(&upload)
                    .send(),
                |_| json!({}),
            )
            .await?;
        self.missing(key).await?;
        self.publish_put(&journal, "cases/deleted", b"delete-me".to_vec(), 0)
            .await?;
        journal
            .observe(
                "delete_object",
                json!({"key":"cases/deleted"}),
                self.s3
                    .delete_object()
                    .bucket(BUCKET)
                    .key("cases/deleted")
                    .send(),
                |_| json!({}),
            )
            .await?;
        self.missing("cases/deleted").await?;
        let id = journal.attempt("put_bad_md5", json!({"object":record("cases/bad-md5",b"check",0), "content_md5":md5(b"wrong"), "expected_rejection":400}))?;
        let result = self
            .s3
            .put_object()
            .bucket(BUCKET)
            .key("cases/bad-md5")
            .body(ByteStream::from_static(b"check"))
            .content_md5(md5(b"wrong"))
            .send()
            .await;
        match &result {
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 400) =>
            {
                journal.rejected(&id, 400)?
            }
            _ => {
                journal.outcome(&id, &result, json!({}))?;
                result?;
                return Err("server accepted an invalid Content-MD5".into());
            }
        }
        self.missing("cases/bad-md5").await?;
        journal.bind_manifest(&mut values)?;
        save(&self.root, "cases-manifest", &values)?;
        journal.complete(&self.root, "cases-manifest")?;
        Ok(
            json!({"overwrite_versions":4, "read_after_write_checks":12, "multipart_bytes":data.len(), "multipart_parts":4, "abort":true, "range_bytes":100, "bad_md5_rejected":true, "unicode_key":true, "copy":true, "delete":true}),
        )
    }
    pub async fn drop_bucket(&self) -> Result<Value> {
        match self.s3.head_bucket().bucket(BUCKET).send().await {
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 404) =>
            {
                return Ok(json!({"bucket_already_absent": true}));
            }
            Err(error) => return Err(error.into()),
            Ok(_) => (),
        }
        let mut uploads = Vec::new();
        let mut key_marker = None;
        let mut upload_marker = None;
        let mut markers = BTreeSet::new();
        loop {
            let page = self
                .s3
                .list_multipart_uploads()
                .bucket(BUCKET)
                .set_key_marker(key_marker)
                .set_upload_id_marker(upload_marker)
                .send()
                .await?;
            uploads.extend(page.uploads().iter().cloned());
            if page.is_truncated() != Some(true) {
                break;
            }
            let next_key = page
                .next_key_marker()
                .filter(|s| !s.is_empty())
                .ok_or("missing multipart continuation key")?
                .to_owned();
            let next_upload = page.next_upload_id_marker().map(str::to_owned);
            require(
                markers.insert((next_key.clone(), next_upload.clone())),
                "repeated multipart continuation marker",
            )?;
            key_marker = Some(next_key);
            upload_marker = next_upload;
        }
        let aborted = uploads.len();
        for upload in uploads {
            self.s3
                .abort_multipart_upload()
                .bucket(BUCKET)
                .key(upload.key().ok_or("upload lacks key")?)
                .upload_id(upload.upload_id().ok_or("upload lacks ID")?)
                .send()
                .await?;
        }
        let keys = self.keys("").await?;
        let mut jobs = tokio::task::JoinSet::new();
        for batch in keys.chunks(100) {
            if jobs.len() >= 4 {
                jobs.join_next().await.ok_or("missing delete job")???;
            }
            let objects = batch
                .iter()
                .map(|key| ObjectIdentifier::builder().key(key).build())
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let store = self.clone();
            jobs.spawn(async move {
                let response = store
                    .s3
                    .delete_objects()
                    .bucket(BUCKET)
                    .delete(
                        Delete::builder()
                            .set_objects(Some(objects))
                            .quiet(true)
                            .build()?,
                    )
                    .send()
                    .await?;
                require(
                    response.errors().is_empty(),
                    format!("partial batch deletion failure: {:?}", response.errors()),
                )
            });
        }
        while let Some(result) = jobs.join_next().await {
            result??;
        }
        require(
            self.keys("").await?.is_empty(),
            "bucket still contains objects",
        )?;
        self.s3.delete_bucket().bucket(BUCKET).send().await?;
        let report = json!({"deleted_objects": keys.len(), "aborted_uploads": aborted, "bucket_deleted": true});
        save(&self.root, "cleanup", &report)?;
        Ok(report)
    }
}

pub fn timing(values: &[f64]) -> Result<Value> {
    require(!values.is_empty(), "empty latency sample")?;
    require(
        values.iter().all(|v| v.is_finite() && *v >= 0.),
        "invalid latency sample",
    )?;
    let mut values = values.to_vec();
    values.sort_by(f64::total_cmp);
    let mut report = serde_json::Map::new();
    report.insert("samples".into(), json!(values.len()));
    for p in [50usize, 95, 99] {
        report.insert(
            format!("p{p}_ms"),
            json!(1000. * values[(values.len() * p).div_ceil(100).max(1) - 1]),
        );
    }
    report.insert("max_ms".into(), json!(1000. * values[values.len() - 1]));
    Ok(Value::Object(report))
}
impl Store {
    pub async fn benchmark(&self) -> Result<Value> {
        require(
            self.keys("bench/").await?.is_empty(),
            "benchmark keys already exist; use the full clean lifecycle to avoid dedup/cache-biased rewrites",
        )?;
        let mut entries: Vec<Record> = load(&self.root, "benchmark-manifest")?.unwrap_or_default();
        let mut attempts: Vec<Record> = load(&self.root, "benchmark-attempts")?.unwrap_or_default();
        let mut results = serde_json::Map::new();
        for (size, count) in [
            (4096, number("BENCH_SMALL_REQUESTS", 10000, 1, 1_000_000)?),
            (1024 * 1024, number("BENCH_REQUESTS", 256, 1, 1_000_000)?),
            (
                4 * 1024 * 1024,
                number("BENCH_LARGE_REQUESTS", 128, 1, 1_000_000)?,
            ),
        ] {
            for clients in [1, 16] {
                require(
                    count
                        .checked_mul(size)
                        .is_some_and(|n| n <= 768 * 1024 * 1024),
                    "benchmark preparation exceeds the bounded client memory budget",
                )?;
                let prefix = format!("bench/{size}/clients-{clients}/");
                let prepared = (0..count)
                    .map(|i| {
                        let key = format!("{prefix}{i}");
                        let data = body(&key, size, 0);
                        (key, data)
                    })
                    .collect::<Vec<_>>();
                attempts.extend(prepared.iter().map(|(key, data)| record(key, data, 0)));
                save(&self.root, "benchmark-attempts", &attempts)?;
                let start = Instant::now();
                let mut jobs = tokio::task::JoinSet::new();
                let mut writes = Vec::new();
                let mut failures = Vec::new();
                for (key, data) in prepared {
                    if jobs.len() >= clients {
                        collect_write(
                            jobs.join_next()
                                .await
                                .ok_or("missing benchmark write job")?,
                            &mut writes,
                            &mut failures,
                        );
                    }
                    let store = self.clone();
                    jobs.spawn(async move {
                        let started = Instant::now();
                        let value = store.put(&key, data, 0).await?;
                        Ok((started.elapsed().as_secs_f64(), value))
                    });
                }
                while let Some(result) = jobs.join_next().await {
                    collect_write(result, &mut writes, &mut failures);
                }
                let wall = start.elapsed().as_secs_f64();
                let values = writes.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>();
                entries.extend(values.clone());
                save(&self.root, "benchmark-manifest", &entries)?;
                if !failures.is_empty() {
                    save(&self.root, "benchmark-failures", &failures)?;
                    return Err(format!("{} benchmark writes failed; acknowledged results preserved; clean lifecycle required", failures.len()).into());
                }
                results.insert(
                    format!("put/{size}/clients-{clients}"),
                    rates(
                        timing(&writes.iter().map(|(t, _)| *t).collect::<Vec<_>>())?,
                        count,
                        size,
                        wall,
                    ),
                );
                let start = Instant::now();
                let mut jobs = tokio::task::JoinSet::new();
                let mut reads = Vec::new();
                for value in values {
                    if jobs.len() >= clients {
                        reads.push(
                            jobs.join_next()
                                .await
                                .ok_or("missing benchmark read job")???,
                        );
                    }
                    let store = self.clone();
                    jobs.spawn(async move {
                        let started = Instant::now();
                        store.get(&value).await?;
                        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                            started.elapsed().as_secs_f64(),
                        )
                    });
                }
                while let Some(result) = jobs.join_next().await {
                    reads.push(result??);
                }
                results.insert(
                    format!("get/{size}/clients-{clients}"),
                    rates(timing(&reads)?, count, size, start.elapsed().as_secs_f64()),
                );
                save(
                    &self.root,
                    "benchmark",
                    &json!({"results":results, "scope":"warm GET immediately after PUT; unique incompressible SHAKE-256-generated bodies; generation excluded, signing/transfer/integrity verification included; one run; no mutation retry"}),
                )?;
            }
        }
        Ok(
            json!({"results":results, "scope":"warm GET immediately after PUT; unique incompressible SHAKE-256-generated bodies; generation excluded, signing/transfer/integrity verification included; one run; no mutation retry"}),
        )
    }
}
fn collect_write(
    result: std::result::Result<Result<(f64, Record)>, tokio::task::JoinError>,
    writes: &mut Vec<(f64, Record)>,
    failures: &mut Vec<String>,
) {
    match result {
        Ok(Ok(value)) => writes.push(value),
        Ok(Err(error)) => failures.push(error.to_string()),
        Err(error) => failures.push(error.to_string()),
    }
}
fn rates(mut report: Value, count: usize, size: usize, wall: f64) -> Value {
    report["seconds"] = json!(wall);
    report["ops_per_second"] = json!(count as f64 / wall);
    report["mib_per_second"] = json!((count * size) as f64 / wall / 1048576.);
    report["failures"] = json!(0);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
    };
    /// A loopback-only HTTP fixture; bypasses the production endpoint allowlist
    /// solely in this test module. Never reads an external credential provider.
    fn fixture(responses: Vec<String>) -> (Store, std::thread::JoinHandle<Vec<String>>) {
        fixture_with_stop(responses, None)
    }
    fn fixture_with_stop(
        responses: Vec<String>,
        stop: Option<PathBuf>,
    ) -> (Store, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let mut requests = Vec::new();
            let count = responses.len();
            for response in responses {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let length = request
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                    .unwrap_or(0);
                assert!(length <= 1024 * 1024, "oversized unit request");
                let mut body = vec![0; length];
                socket.read_exact(&mut body).unwrap();
                requests.push(request);
                if requests.len() == count
                    && let Some(path) = &stop
                {
                    fs::File::create_new(path).unwrap();
                }
                socket.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        let config = sdk_config("http://s3:9000")
            .unwrap()
            .to_builder()
            .endpoint_url(endpoint)
            .build();
        (
            Store {
                s3: Client::from_conf(config),
                root: PathBuf::from("/unused-unit-fixture"),
            },
            thread,
        )
    }
    fn response(body: &str, version: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-amz-meta-sha256: {}\r\nx-amz-meta-version: {version}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
            record("key", b"correct", 3).sha256
        )
    }
    #[test]
    fn rejects_external_routes() {
        for url in [
            "https://s3.amazonaws.com",
            "http://s3:9000/",
            "http://s3:9000@evil",
            "http://localhost:9000",
            "http://s3api1:8333",
        ] {
            assert!(local_endpoint(url).is_err(), "{url}");
        }
    }
    #[test]
    fn deterministic_python_body() {
        let hex = body("cases/unicode/café + %.bin", 32, 3)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(
            hex,
            "7e8d44dd0dad1dab579f188366819cecf92e5a0e97d4d1cb8430e243546c31f0"
        );
        assert_eq!(md5(b"check"), "C6RDnumkbZ2fFMYPiPRfhw==");
    }
    #[test]
    fn nearest_rank_timing() {
        let report = timing(&[0.001, 0.004, 0.002, 0.003]).unwrap();
        assert_eq!(report["p50_ms"], 2.);
        assert_eq!(report["p95_ms"], 4.);
        assert_eq!(report["samples"], 4);
        assert!(timing(&[]).is_err());
    }
    #[tokio::test]
    async fn exact_body_passes() {
        let (store, server) = fixture(vec![response("correct", "3")]);
        assert_eq!(store.get(&record("key", b"correct", 3)).await.unwrap(), 7);
        let requests = server.join().unwrap();
        assert!(requests[0].contains("GET /lab-objects/key"));
        assert!(requests[0].contains("/us-east-1/s3/aws4_request"));
    }
    #[tokio::test]
    async fn range_requires_http_206() {
        let (store, server) = fixture(vec![response("correct", "3")]);
        let result = store
            .s3
            .get_object()
            .bucket(BUCKET)
            .key("key")
            .range("bytes=100-199")
            .customize()
            .interceptor(RangeStatus)
            .send()
            .await;
        assert!(result.is_err());
        server.join().unwrap();
    }
    #[tokio::test]
    async fn mutation_signs_the_complete_payload_once() {
        let (store, server) = fixture(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        let value = store.put("key", b"check".to_vec(), 2).await.unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        let headers = requests[0].to_ascii_lowercase();
        assert!(headers.contains(&format!("x-amz-content-sha256: {}", value.sha256)));
        assert!(headers.contains("content-md5:"));
        assert!(headers.contains("x-amz-meta-version: 2"));
        assert!(!headers.contains("unsigned-payload"));
    }
    #[test]
    fn sdk_deadlines_and_single_attempt_are_explicit() {
        let config = sdk_config("http://s3:9000").unwrap();
        let timeouts = config.timeout_config().unwrap();
        assert_eq!(timeouts.connect_timeout(), Some(Duration::from_secs(3)));
        assert_eq!(timeouts.read_timeout(), Some(Duration::from_secs(15)));
        assert_eq!(timeouts.operation_timeout(), Some(Duration::from_secs(15)));
        assert_eq!(config.retry_config().unwrap().max_attempts(), 1);
    }

    // These sockets have already connected. They exercise response headers,
    // mutation/error body parsing and cancellation close, not connect timeout.
    fn deadline_fixture(
        initial: &'static [u8],
        trickle: &'static [u8],
    ) -> (Store, std::thread::JoinHandle<(Vec<String>, bool)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let accept = || {
                let expires = Instant::now() + Duration::from_secs(3);
                loop {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(1)))
                                .unwrap();
                            socket
                                .set_write_timeout(Some(Duration::from_secs(1)))
                                .unwrap();
                            let mut header = Vec::new();
                            let mut byte = [0];
                            while !header.ends_with(b"\r\n\r\n") {
                                assert!(header.len() < 16 * 1024);
                                socket.read_exact(&mut byte).unwrap();
                                header.push(byte[0]);
                            }
                            return (socket, String::from_utf8(header).unwrap());
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < expires, "missing fixture request");
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => panic!("fixture accept: {error}"),
                    }
                }
            };
            let (mut failed, request) = accept();
            failed.write_all(initial).unwrap();
            failed
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            let closure = std::thread::spawn(move || {
                let expires = Instant::now() + Duration::from_secs(2);
                let mut byte = [0];
                while Instant::now() < expires {
                    if !trickle.is_empty()
                        && let Err(error) = failed.write_all(trickle)
                    {
                        match error.kind() {
                            std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted => return true,
                            _ => panic!("fixture trickle write: {error}"),
                        }
                    }
                    match failed.read(&mut byte) {
                        Ok(0) => return true,
                        Ok(_) => panic!("unexpected bytes after empty mutation request"),
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                            ) =>
                        {
                            return true;
                        }
                        Err(error) => panic!("fixture close probe: {error}"),
                    }
                }
                false
            });
            let (mut healthy, next) = accept();
            healthy
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            (vec![request, next], closure.join().unwrap())
        });
        let config = sdk_config("http://s3:9000").unwrap();
        let timeout = config
            .timeout_config()
            .unwrap()
            .to_builder()
            .operation_timeout(Duration::from_millis(200))
            .build();
        let config = config
            .to_builder()
            .endpoint_url(endpoint)
            .timeout_config(timeout)
            .build();
        (
            Store {
                s3: Client::from_conf(config),
                root: history_root(),
            },
            server,
        )
    }

    #[tokio::test]
    async fn operation_deadline_bounds_headers_mutation_and_error_bodies() {
        const OK: &[u8] =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        const ERROR: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        const CHUNK: &[u8] = b"1\r\n \r\n";
        for (name, initial, trickle) in [
            ("stalled headers", b"".as_slice(), b"".as_slice()),
            (
                "trickled headers",
                b"HTTP/1.1 200 OK\r\nX-Slow: ".as_slice(),
                b"x".as_slice(),
            ),
            ("stalled mutation body", OK, b"".as_slice()),
            ("trickled mutation body", OK, CHUNK),
            ("stalled error body", ERROR, b"".as_slice()),
            ("trickled error body", ERROR, CHUNK),
        ] {
            let (store, server) = deadline_fixture(initial, trickle);
            let journal = Journal::create(&store.root, "cases").unwrap();
            let id = journal
                .attempt("copy", json!({"key":"deadline-copy"}))
                .unwrap();
            let started = Instant::now();
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                store
                    .s3
                    .copy_object()
                    .bucket(BUCKET)
                    .key("deadline-copy")
                    .copy_source(format!("{BUCKET}/source"))
                    .send(),
            )
            .await
            .expect("SDK operation deadline did not terminate mutation");
            assert!(
                matches!(&result, Err(aws_sdk_s3::error::SdkError::TimeoutError(_))),
                "{name}: {result:?}",
            );
            assert!(started.elapsed() >= Duration::from_millis(100), "{name}");
            assert!(started.elapsed() < Duration::from_secs(1), "{name}");
            journal.outcome(&id, &result, Value::Null).unwrap();
            store
                .publish_put(&journal, "healthy", vec![], 0)
                .await
                .unwrap();
            let inventory = crate::publication::inventory(&store.root).unwrap();
            assert_eq!(inventory["ambiguous"], 1, "{name}");
            assert_eq!(inventory["acknowledged"], 1, "{name}");
            let (requests, closed) = tokio::task::spawn_blocking(move || server.join().unwrap())
                .await
                .unwrap();
            assert!(closed, "{name}: timed-out connection was not closed");
            assert_eq!(requests.len(), 2, "{name}: mutation was retried");
            assert_eq!(requests[0].split_whitespace().next(), Some("PUT"));
            assert_eq!(
                requests[0]
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .split('?')
                    .next(),
                Some("/lab-objects/deadline-copy"),
            );
            assert!(
                requests[0]
                    .to_ascii_lowercase()
                    .contains("x-amz-copy-source:")
            );
            assert_eq!(requests[1].split_whitespace().next(), Some("PUT"));
            assert_eq!(
                requests[1]
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .split('?')
                    .next(),
                Some("/lab-objects/healthy"),
            );
            fs::remove_dir_all(store.root).unwrap();
        }
    }
    #[tokio::test]
    async fn operation_deadline_stops_seed_admission_without_manifest() {
        let (store, server) = deadline_fixture(b"", b"");
        let started = Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            store.seed_entries(
                [
                    ("data/timed-out".into(), 0),
                    ("data/not-admitted".into(), 0),
                ],
                1,
            ),
        )
        .await
        .expect("seed did not finish after its issued mutation timed out");
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        let inventory = crate::publication::inventory(&store.root).unwrap();
        assert_eq!(inventory["operations"].as_array().unwrap().len(), 1);
        assert_eq!(inventory["ambiguous"], 1);
        assert_eq!(inventory["acknowledged"], 0);
        assert!(!store.root.join("manifest.json").exists());
        assert!(!store.root.join("seed.json").exists());
        store.put("healthy", vec![], 0).await.unwrap();
        let (requests, closed) = tokio::task::spawn_blocking(move || server.join().unwrap())
            .await
            .unwrap();
        assert!(closed);
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0]
                .split_whitespace()
                .nth(1)
                .unwrap()
                .split('?')
                .next(),
            Some("/lab-objects/data/timed-out")
        );
        assert_eq!(
            requests[1]
                .split_whitespace()
                .nth(1)
                .unwrap()
                .split('?')
                .next(),
            Some("/lab-objects/healthy")
        );
        fs::remove_dir_all(store.root).unwrap();
    }
    #[tokio::test]
    async fn corruption_and_staleness_fail() {
        for (body, version, message) in [
            ("corrupt", "3", "checksum"),
            ("cor", "3", "checksum"),
            ("correct", "2", "version"),
        ] {
            let (store, server) = fixture(vec![response(body, version)]);
            assert!(
                store
                    .get(&record("key", b"correct", 3))
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
            server.join().unwrap();
        }
    }
    #[tokio::test]
    async fn unavailable_is_not_absent() {
        for status in [404, 503] {
            let (store, server) = fixture(vec![format!(
                "HTTP/1.1 {status} failure\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )]);
            assert_eq!(store.missing("key").await.is_ok(), status == 404);
            assert_eq!(server.join().unwrap().len(), 1);
        }
    }
    #[tokio::test]
    async fn bucket_absence_requires_exact_not_found() {
        for status in [200, 404, 503] {
            let (store, server) = fixture(vec![format!(
                "HTTP/1.1 {status} status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )]);
            assert_eq!(store.confirm_absent().await.is_ok(), status == 404);
            let requests = server.join().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].starts_with("HEAD /lab-objects"));
        }
    }
    #[tokio::test]
    async fn repeated_listing_token_fails() {
        let xml = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>repeated</NextContinuationToken></ListBucketResult>";
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
            xml.len()
        );
        let (store, server) = fixture(vec![reply.clone(), reply]);
        assert!(
            store
                .keys("prefix")
                .await
                .unwrap_err()
                .to_string()
                .contains("repeated")
        );
        server.join().unwrap();
    }
    fn history_root() -> PathBuf {
        let root = std::env::current_dir()
            .unwrap()
            .join("../.build/unit")
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir_all(&root).unwrap();
        root
    }
    fn xml_reply(xml: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
            xml.len()
        )
    }
    #[tokio::test]
    async fn missing_ack_is_a_failed_result() {
        let empty =
            xml_reply("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>");
        let (mut store, server) = fixture(vec![empty]);
        store.root = history_root();
        save(
            &store.root,
            "manifest",
            &vec![record("data/key", b"correct", 3)],
        )
        .unwrap();
        assert!(
            store
                .verify(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("acknowledged")
        );
        server.join().unwrap();
    }
    #[tokio::test]
    async fn historical_churn_is_read_again() {
        let listing = xml_reply(
            "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>churn/previous/1</Key></Contents></ListBucketResult>",
        );
        let (mut store, server) = fixture(vec![listing, response("correct", "3")]);
        store.root = history_root();
        let value = record("churn/previous/1", b"correct", 3);
        save(
            &store.root,
            "fault-history",
            &json!([{"object":value,"acked":true}]),
        )
        .unwrap();
        assert_eq!(store.verify(false).await.unwrap()["objects_verified"], 1);
        assert!(
            server
                .join()
                .unwrap()
                .last()
                .unwrap()
                .starts_with("GET /lab-objects/churn/previous/1")
        );
    }

    #[tokio::test]
    async fn churn_retry_preserves_evidence_without_requests() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = sdk_config("http://s3:9000")
            .unwrap()
            .to_builder()
            .endpoint_url(format!("http://{}", listener.local_addr().unwrap()))
            .build();
        let store = Store {
            s3: Client::from_conf(config),
            root: history_root(),
        };
        save(&store.root, "manifest", &[record("data/key", b"body", 1)]).unwrap();
        let stop = store.root.join("stop-churn");
        fs::write(&stop, b"").unwrap();
        assert_eq!(store.churn().await.unwrap()["attempted_objects"], 0);
        fs::remove_file(stop).unwrap();

        let names = ["churn.jsonl", "churn-run.json", "churn.json"];
        let journal = store.root.join(names[0]);
        fs::write(&journal, b"{\"stage\":\"ack\",\"key\":\"churn/prior/0\"}\n").unwrap();
        let cases = [
            ("all", names.as_slice()),
            ("journal-only", &names[0..1]),
            ("run-only", &names[1..2]),
            ("report-only", &names[2..3]),
        ];
        for (case, retained) in cases {
            let mut retry = store.clone();
            retry.root = store.root.join(case);
            save(&retry.root, "manifest", &[record("data/key", b"body", 1)]).unwrap();
            for name in retained {
                fs::copy(store.root.join(name), retry.root.join(name)).unwrap();
            }
            let error = tokio::time::timeout(Duration::from_secs(1), retry.churn())
                .await
                .expect("retry did not refuse before contacting S3")
                .unwrap_err();
            assert!(error.to_string().contains("churn"), "{error}");
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            for name in names {
                let bytes = fs::read(retry.root.join(name));
                if retained.contains(&name) {
                    assert_eq!(bytes.unwrap(), fs::read(store.root.join(name)).unwrap());
                } else {
                    assert_eq!(bytes.unwrap_err().kind(), std::io::ErrorKind::NotFound);
                }
            }
        }
    }

    #[tokio::test]
    async fn standalone_churn_writer_records_ack_and_ambiguity_for_an_independent_reader() {
        let root = history_root();
        let id = "aabbccddeeff00112233445566778899";
        save(&root, "case", &json!({"id":id})).unwrap();
        let (mut store, server) = fixture_with_stop(
            vec![
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            ],
            Some(root.join("stop-churn")),
        );
        store.root = root.clone();
        let wall_start = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let report = store.churn_writer().await.unwrap();
        assert_eq!(report, json!({"attempts":2,"stopped_by_controller":true}));
        let requests = server.join().unwrap();
        for (sequence, request) in requests.iter().enumerate() {
            let mut request_line = request.lines().next().unwrap().split_whitespace();
            assert_eq!(request_line.next(), Some("PUT"));
            let path = request_line.next().unwrap().split('?').next().unwrap();
            assert_eq!(path, format!("/lab-objects/churn/{id}/{sequence:08}"));
        }
        let events = fs::read_to_string(root.join("churn.jsonl")).unwrap();
        let records = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 4);
        for (sequence, (pair, stage)) in records
            .as_chunks::<2>()
            .0
            .iter()
            .zip(["ack", "ambiguous"])
            .enumerate()
        {
            let key = format!("churn/{id}/{sequence:08}");
            assert_eq!(pair[0]["stage"], "attempt");
            assert_eq!(pair[0]["object"]["key"], key);
            assert_eq!(pair[1]["stage"], stage);
            assert_eq!(pair[1]["key"], key);
            assert!(pair[1]["time"].as_f64().unwrap() >= wall_start);
            assert!(pair[1]["seconds"].as_f64().unwrap() >= 0.);
        }
        let (objects, required) = expected(&root, true).unwrap();
        assert_eq!(objects.len(), 2);
        assert_eq!(required, BTreeSet::from([format!("churn/{id}/00000000")]));
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn combined_churn_preserves_wrong_read_as_a_failed_trial() {
        let root = history_root();
        let old = record("data/prior", b"correct", 3);
        save(&root, "manifest", &[&old]).unwrap();
        let (mut store, server) = fixture(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            response("changed", "3"),
        ]);
        store.root = root.clone();
        let error = store.churn().await.unwrap_err();
        assert!(error.is::<ObjectMismatch>());
        assert!(server.join().unwrap()[1].starts_with("GET /lab-objects/data/prior"));
        let events = fs::read_to_string(root.join("churn.jsonl")).unwrap();
        let records = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 3);
        assert_eq!(records[1]["stage"], "ack");
        assert_eq!(records[2]["stage"], "wrong");
        assert_eq!(records[2]["key"], old.key);
        assert!(!root.join("churn.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn unknown_prefix_is_a_failed_result() {
        let listing = xml_reply(
            "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>untracked</Key></Contents></ListBucketResult>",
        );
        let (mut store, server) = fixture(vec![listing]);
        store.root = history_root();
        assert!(
            store
                .verify(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("untracked")
        );
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        let path = requests[0].split_whitespace().nth(1).unwrap();
        let url = reqwest::Url::parse(&format!("http://127.0.0.1{path}")).unwrap();
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "list-type" && value == "2")
        );
        assert!(
            url.query_pairs()
                .all(|(key, value)| key != "prefix" || value.is_empty())
        );
    }
    #[tokio::test]
    async fn partial_delete_does_not_delete_bucket() {
        let upload_xml = "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>";
        let list_xml = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>key</Key></Contents></ListBucketResult>";
        let delete_xml =
            "<DeleteResult><Error><Key>key</Key><Code>AccessDenied</Code></Error></DeleteResult>";
        let xml_reply = |xml: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            )
        };
        let (store, server) = fixture(vec![
            xml_reply(""),
            xml_reply(upload_xml),
            xml_reply(list_xml),
            xml_reply(delete_xml),
        ]);
        let error = store.drop_bucket().await.unwrap_err().to_string();
        assert!(error.contains("partial batch deletion"), "{error}");
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(!requests.iter().any(|r| r.starts_with("DELETE ")));
    }

    fn empty_object_response() -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nx-amz-meta-sha256: {}\r\nx-amz-meta-version: 0\r\nConnection: close\r\n\r\n",
            record("key", b"", 0).sha256
        )
    }
    fn delayed_fixture(
        header_delay: Duration,
        body_delay: Duration,
        headers: String,
        body: Vec<u8>,
    ) -> (
        Store,
        tokio::sync::oneshot::Receiver<()>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (sent, received) = tokio::sync::oneshot::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let _ = sent.send(());
            std::thread::sleep(header_delay);
            if socket.write_all(headers.as_bytes()).is_err() {
                return;
            }
            std::thread::sleep(body_delay);
            let _ = socket.write_all(&body);
        });
        let config = sdk_config("http://s3:9000")
            .unwrap()
            .to_builder()
            .endpoint_url(endpoint)
            .build();
        (
            Store {
                s3: Client::from_conf(config),
                root: history_root(),
            },
            received,
            server,
        )
    }
    #[tokio::test]
    async fn range_body_has_one_total_deadline() {
        let headers = "HTTP/1.1 206 Partial Content\r\nContent-Length: 100\r\nContent-Range: bytes 100-199/1048576\r\nConnection: close\r\n\r\n".into();
        let (store, _, server) = delayed_fixture(
            Duration::ZERO,
            Duration::from_millis(500),
            headers,
            vec![b'x'; 100],
        );
        let response = store
            .s3
            .get_object()
            .bucket(BUCKET)
            .key("key")
            .range("bytes=100-199")
            .customize()
            .interceptor(RangeStatus)
            .send()
            .await
            .unwrap();
        let started = Instant::now();
        let error = read_range(response, &[b'x'; 100], Duration::from_millis(40))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("total body deadline"));
        assert!(started.elapsed() < Duration::from_millis(400));
        server.join().unwrap();
    }
    #[tokio::test]
    async fn object_stream_bounds_trickle_duration_and_excess_before_eof() {
        for oversized in [false, true] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let value = record("key", &[b'x'; 64], 0);
            let hash = value.sha256.clone();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut header = Vec::new();
                let mut byte = [0];
                while !header.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    header.push(byte[0]);
                }
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nx-amz-meta-sha256: {hash}\r\nx-amz-meta-version: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(headers.as_bytes()).unwrap();
                if oversized {
                    if socket
                        .write_all(format!("41\r\n{}\r\n", "x".repeat(65)).as_bytes())
                        .is_err()
                    {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                } else {
                    for _ in 0..64 {
                        if socket.write_all(b"1\r\nx\r\n").is_err() {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let _ = socket.write_all(b"0\r\n\r\n");
            });
            let store = Store {
                s3: Client::from_conf(
                    sdk_config("http://s3:9000")
                        .unwrap()
                        .to_builder()
                        .endpoint_url(endpoint)
                        .build(),
                ),
                root: history_root(),
            };
            let response = store
                .s3
                .get_object()
                .bucket(BUCKET)
                .key("key")
                .send()
                .await
                .unwrap();
            let started = Instant::now();
            let result = read_object(response, &value, Duration::from_millis(40))
                .await
                .unwrap_err()
                .to_string();
            assert!(started.elapsed() < Duration::from_millis(400));
            assert!(
                result.contains(if oversized {
                    "exceeds witnessed size"
                } else {
                    "total body deadline"
                }),
                "{result}"
            );
            server.join().unwrap();
        }
    }
    #[tokio::test]
    async fn incomplete_publication_blocks_verify_before_listing() {
        let (mut store, server) = fixture(vec![]);
        store.root = history_root();
        let journal = Journal::create(&store.root, "seed").unwrap();
        let id = journal
            .attempt("put", json!({"object":record("data/lost",b"ack",0)}))
            .unwrap();
        journal
            .outcome(&id, &Ok::<_, std::io::Error>(()), json!({}))
            .unwrap();
        let error = store.verify(false).await.unwrap_err().to_string();
        assert!(error.contains("incomplete publication history"), "{error}");
        server.join().unwrap();
    }
    #[test]
    fn phase_seal_binds_durable_manifest_and_rejects_later_pending_work() {
        let root = history_root();
        let journal = Journal::create(&root, "seed").unwrap();
        let value = record("data/key", b"", 0);
        let id = journal.attempt("put", json!({"object":value})).unwrap();
        journal
            .outcome(&id, &Ok::<_, std::io::Error>(()), json!({"object":value}))
            .unwrap();
        let mut values = vec![value];
        journal.bind_manifest(&mut values).unwrap();
        save(&root, "manifest", &values).unwrap();
        assert!(expected(&root, false).is_err());
        journal.complete(&root, "manifest").unwrap();
        assert_eq!(expected(&root, false).unwrap().1.len(), 1);
        let mut changed = values.clone();
        changed[0].size += 1;
        save(&root, "manifest", &changed).unwrap();
        assert!(
            expected(&root, false)
                .unwrap_err()
                .to_string()
                .contains("differs")
        );
        save(&root, "manifest", &values).unwrap();
        assert!(expected(&root, false).is_ok());
        let later = Journal::create(&root, "cases").unwrap();
        later
            .attempt("put", json!({"key":"cases/pending"}))
            .unwrap();
        assert!(expected(&root, false).is_err());
    }
    #[test]
    fn repeated_completed_cases_keep_earlier_witnesses_valid() {
        let root = history_root();
        for _ in 0..2 {
            let journal = Journal::create(&root, "cases").unwrap();
            let mut values = vec![record("cases/key", b"", 0)];
            let id = journal.attempt("put", json!({"object":values[0]})).unwrap();
            journal
                .outcome(&id, &Ok::<_, std::io::Error>(()), json!({}))
                .unwrap();
            journal.bind_manifest(&mut values).unwrap();
            save(&root, "cases-manifest", &values).unwrap();
            journal.complete(&root, "cases-manifest").unwrap();
            assert!(expected(&root, false).is_ok());
        }
        assert_eq!(
            crate::publication::inventory(&root).unwrap()["acknowledged"],
            2
        );
    }
    #[tokio::test]
    async fn oversized_206_is_rejected() {
        let reply = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 101\r\nContent-Range: bytes 100-199/1048576\r\nConnection: close\r\n\r\n{}",
            "x".repeat(101)
        );
        let (store, server) = fixture(vec![reply]);
        let response = store
            .s3
            .get_object()
            .bucket(BUCKET)
            .key("key")
            .range("bytes=100-199")
            .customize()
            .interceptor(RangeStatus)
            .send()
            .await
            .unwrap();
        assert!(
            read_range(response, &[b'x'; 100], Duration::from_secs(1))
                .await
                .unwrap_err()
                .to_string()
                .contains("length mismatch")
        );
        server.join().unwrap();
    }
    #[tokio::test]
    async fn range_stream_accepts_exact_bytes_and_rejects_chunked_excess() {
        for oversized in [false, true] {
            let (header, payload) = if oversized {
                (
                    "Transfer-Encoding: chunked\r\n".to_owned(),
                    format!("65\r\n{}\r\n0\r\n\r\n", "x".repeat(101)),
                )
            } else {
                ("Content-Length: 100\r\n".to_owned(), "x".repeat(100))
            };
            let reply = format!(
                "HTTP/1.1 206 Partial Content\r\n{header}Content-Range: bytes 100-199/1048576\r\nConnection: close\r\n\r\n{payload}"
            );
            let (store, server) = fixture(vec![reply]);
            let response = store
                .s3
                .get_object()
                .bucket(BUCKET)
                .key("key")
                .range("bytes=100-199")
                .customize()
                .interceptor(RangeStatus)
                .send()
                .await
                .unwrap();
            let result = read_range(response, &[b'x'; 100], Duration::from_secs(1)).await;
            if oversized {
                assert!(result.unwrap_err().to_string().contains("oversized range"));
            } else {
                result.unwrap();
            }
            server.join().unwrap();
        }
    }
    #[tokio::test]
    async fn later_seed_failure_preserves_prior_ack() {
        let (mut store, server) = fixture(vec![
            xml_reply(""),
            empty_object_response(),
            "HTTP/1.1 503 unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        store.root = history_root();
        assert!(
            store
                .seed_entries(vec![("data/first".into(), 0), ("data/later".into(), 0)], 1)
                .await
                .is_err()
        );
        let inventory = crate::publication::inventory(&store.root).unwrap();
        assert_eq!(inventory["acknowledged"], 1);
        assert_eq!(inventory["ambiguous"], 1);
        assert!(!store.root.join("manifest.json").exists());
        server.join().unwrap();
    }
    #[tokio::test]
    async fn seed_manifest_requires_verified_readback() {
        for valid in [false, true] {
            let reply = if valid {
                empty_object_response()
            } else {
                response("corrupt", "0")
            };
            let (mut store, server) = fixture(vec![xml_reply(""), reply]);
            store.root = history_root();
            assert_eq!(
                store
                    .seed_entries(vec![("data/key".into(), 0)], 1)
                    .await
                    .is_ok(),
                valid
            );
            assert_eq!(store.root.join("manifest.json").exists(), valid);
            if valid {
                let copied = history_root();
                fs::copy(
                    store.root.join("manifest.json"),
                    copied.join("manifest.json"),
                )
                .unwrap();
                assert!(
                    expected(&copied, false)
                        .unwrap_err()
                        .to_string()
                        .contains("history is missing")
                );
                assert!(expected(&store.root, false).is_ok());
            }
            assert_eq!(
                crate::publication::inventory(&store.root).unwrap()["acknowledged"],
                1
            );
            server.join().unwrap();
        }
    }
    #[tokio::test]
    async fn failing_case_readback_retains_publishing_ack() {
        let (mut store, server) = fixture(vec![xml_reply(""), response("corrupt", "0")]);
        store.root = history_root();
        assert!(store.cases().await.is_err());
        let inventory = crate::publication::inventory(&store.root).unwrap();
        assert_eq!(inventory["acknowledged"], 1);
        assert_eq!(
            inventory["operations"][0]["attempt"]["context"]["object"]["key"],
            "cases/unicode/café + %.bin"
        );
        assert!(!store.root.join("cases-manifest.json").exists());
        server.join().unwrap();
    }
    #[tokio::test]
    async fn cancelling_inflight_put_leaves_durable_ambiguity() {
        let (store, received, server) = delayed_fixture(
            Duration::from_millis(200),
            Duration::ZERO,
            xml_reply(""),
            vec![],
        );
        let journal = Journal::create(&store.root, "seed").unwrap();
        let root = store.root.clone();
        let task =
            tokio::spawn(
                async move { store.publish_put(&journal, "data/pending", vec![], 0).await },
            );
        received.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let inventory = crate::publication::inventory(&root).unwrap();
        assert_eq!(inventory["acknowledged"], 0);
        assert_eq!(inventory["ambiguous"], 1);
        assert_eq!(inventory["operations"][0]["status"], "ambiguous_pending");
        server.join().unwrap();
    }
    #[tokio::test]
    async fn seed_failure_drains_other_issued_mutations() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().unwrap();
                handlers.push(std::thread::spawn(move || {
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut byte = [0];
                    while !bytes.ends_with(b"\r\n\r\n") {
                        socket.read_exact(&mut byte).unwrap();
                        bytes.push(byte[0]);
                    }
                    let request = String::from_utf8(bytes).unwrap();
                    let response = if request.starts_with("PUT ")
                        && request
                            .lines()
                            .next()
                            .unwrap()
                            .split_whitespace()
                            .nth(1)
                            .unwrap()
                            .split('?')
                            .next()
                            == Some("/lab-objects/data/bad")
                    {
                        "HTTP/1.1 503 unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .into()
                    } else if request.starts_with("PUT ") {
                        std::thread::sleep(Duration::from_millis(100));
                        xml_reply("")
                    } else {
                        empty_object_response()
                    };
                    socket.write_all(response.as_bytes()).unwrap();
                }));
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });
        let store = Store {
            s3: Client::from_conf(
                sdk_config("http://s3:9000")
                    .unwrap()
                    .to_builder()
                    .endpoint_url(endpoint)
                    .build(),
            ),
            root: history_root(),
        };
        assert!(
            store
                .seed_entries(vec![("data/bad".into(), 0), ("data/good".into(), 0)], 2)
                .await
                .is_err()
        );
        let inventory = crate::publication::inventory(&store.root).unwrap();
        assert_eq!(inventory["acknowledged"], 1);
        assert_eq!(inventory["ambiguous"], 1);
        assert!(!store.root.join("manifest.json").exists());
        server.join().unwrap();
    }
}
