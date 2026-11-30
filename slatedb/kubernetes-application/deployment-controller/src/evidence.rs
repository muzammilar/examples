use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("UTC clock")
        .as_nanos()
}
pub fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        now(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
pub fn directory(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Owned directory must be absolute");
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(m) => ensure!(
                m.file_type().is_dir(),
                "Non-real directory: {}",
                current.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
pub fn regular(path: &Path) -> Result<()> {
    directory_existing(path.parent().context("File parent")?)?;
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_file(),
        "Non-regular evidence: {}",
        path.display()
    );
    Ok(())
}
pub fn directory_existing(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        ensure!(
            fs::symlink_metadata(&current)?.file_type().is_dir(),
            "Linked/non-real directory: {}",
            current.display()
        );
    }
    Ok(())
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    regular(path)?;
    Ok(fs::read(path)?)
}
pub fn text(path: &Path) -> Result<String> {
    Ok(String::from_utf8(read(path)?)?)
}
pub fn load(path: &Path) -> Result<Value> {
    serde_json::from_slice(&read(path)?)
        .with_context(|| format!("Invalid JSON: {}", path.display()))
}
pub fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}
pub fn file_hash(path: &Path) -> Result<String> {
    regular(path)?;
    let mut source = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn sync(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}
pub fn seal(path: &Path, bytes: &[u8]) -> Result<()> {
    directory(path.parent().context("Receipt parent")?)?;
    if path.try_exists()? {
        ensure!(
            read(path)? == bytes,
            "Immutable evidence differs: {}",
            path.display()
        );
        sync(path)?;
        return sync(path.parent().unwrap());
    }
    let temp = path
        .parent()
        .unwrap()
        .join(format!(".controller-{}", unique()));
    let result = (|| {
        let mut out = OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(&temp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        fs::hard_link(&temp, path)?;
        sync(path.parent().unwrap())
    })();
    if temp.exists() {
        fs::remove_file(&temp)?;
        sync(path.parent().unwrap())?;
    }
    result
}
pub fn save(path: &Path, value: &Value) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    seal(path, &data)
}
pub fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    directory_existing(path)?;
    let mut list = fs::read_dir(path)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    list.sort();
    Ok(list)
}
pub fn tree(path: &Path) -> Result<Value> {
    directory_existing(path)?;
    let mut result = serde_json::Map::new();
    fn walk(base: &Path, path: &Path, out: &mut serde_json::Map<String, Value>) -> Result<()> {
        for p in entries(path)? {
            let kind = fs::symlink_metadata(&p)?.file_type();
            if kind.is_dir() {
                walk(base, &p, out)?
            } else {
                ensure!(kind.is_file(), "Non-regular tree entry: {}", p.display());
                out.insert(
                    p.strip_prefix(base)?.to_string_lossy().into_owned(),
                    json!(file_hash(&p)?),
                );
            }
        }
        Ok(())
    }
    walk(path, path, &mut result)?;
    Ok(Value::Object(result))
}
pub fn run_name(name: &str) -> Result<()> {
    ensure!(
        name.starts_with("run-") && name.len() > 4 && name[4..].bytes().all(|c| c.is_ascii_digit()),
        "Invalid run identifier"
    );
    Ok(())
}
pub fn source_digest(cases: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    for case in entries(cases)? {
        directory_existing(&case)?;
        for path in entries(&case)? {
            if matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("fixture.json" | "a.jsonl" | "b.jsonl" | "case-status.json")
            ) {
                digest.update(
                    format!("cases/{}", path.strip_prefix(cases)?.to_string_lossy()).as_bytes(),
                );
                digest.update(read(&path)?);
            }
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}
pub fn require_cases(results: &Path) -> Result<Vec<String>> {
    let mut cases = Vec::new();
    let mut prerequisite = false;
    let mut declared = std::collections::BTreeSet::new();
    for receipt in entries(&results.join("case-receipts"))? {
        let value = load(&receipt)?;
        let name = string(&value, "run")?;
        run_name(name)?;
        let case = results.join("cases").join(name);
        directory_existing(&case).context("Declared case directory missing")?;
        ensure!(
            file_hash(&case.join("fixture.json"))? == string(&value, "fixture_sha256")?,
            "Declared fixture changed"
        );
        declared.insert(name.to_owned());
    }
    for receipt in entries(results)? {
        let filename = receipt.file_name().unwrap().to_string_lossy();
        if filename.starts_with("trial-") && filename.ends_with(".json") {
            let value = load(&receipt)?;
            let name = string(&value, "run")?;
            let case = results.join("cases").join(name);
            if case.exists() {
                declared.insert(name.into());
            } else {
                let mut archived = false;
                for generation in entries(&results.join("retired"))? {
                    if generation.join("cases").join(name).exists() {
                        directory_existing(&generation.join("cases").join(name))?;
                        archived = true;
                        break;
                    }
                }
                ensure!(archived, "Declared trial case directory missing: {name}");
            }
        }
    }

    let control = results.join("control-case");
    let control = if control.exists() {
        Some(text(&control)?.trim().to_owned())
    } else {
        None
    };
    for path in entries(&results.join("cases"))? {
        directory_existing(&path)?;
        let name = path
            .file_name()
            .context("Case name")?
            .to_str()
            .context("UTF8 case")?
            .to_owned();
        run_name(&name)?;
        let fixture = load(&path.join("fixture.json"))?;
        ensure!(fixture["run"] == name, "Fixture/run identity differs");
        let status_path = path.join("case-status.json");
        let status = if status_path.exists() {
            Some(load(&status_path)?)
        } else {
            None
        };
        if path.join("storage-contract.json").exists() {
            ensure!(
                load(&path.join("storage-contract.json"))?["passed"] == true,
                "Failed storage prerequisite"
            );
            prerequisite = true;
            continue;
        }
        if let Some(status) = &status {
            if status["pre_input_failure"] == true {
                ensure!(
                    status["passed"] == false
                        && read(&path.join("a.jsonl"))?.is_empty()
                        && !path.join("opened-a.json").exists(),
                    "Invalid pre-input failure classification"
                );
                declared.remove(&name);
                continue;
            }
            ensure!(
                status["passed"] == true,
                "Failed source case blocks qualification"
            );
        }
        ensure!(
            !results.join(format!("failure-{name}.json")).exists(),
            "Controller failure blocks qualification: {name}"
        );
        regular(&path.join("a.jsonl")).context("Missing required writer-a journal")?;
        if status.is_none() {
            ensure!(
                control.as_deref() == Some(&name) && path.join("done-a.json").exists(),
                "Incomplete source case blocks qualification: {name}"
            );
        }
        if status.as_ref().is_some_and(|v| v["kind"] == "fencing") {
            ensure!(
                load(&path.join("fenced-a.json"))?["native_kind"] == "Closed(Fenced)",
                "Missing/invalid native fencing proof"
            );
            regular(&path.join("b.jsonl")).context("Missing successor journal")?;
        }
        let rows = integer(&fixture, "rows")?;
        let a = journal_acknowledgements(&path.join("a.jsonl"), "a", rows)?;
        let b = if path.join("b.jsonl").exists() {
            journal_acknowledgements(&path.join("b.jsonl"), "b", rows)?
        } else {
            0
        };
        if let Some(status) = &status {
            ensure!(
                status["a_acknowledged"] == a && status["b_acknowledged"] == b,
                "Completed case ACK counts differ from required journals"
            );
            if status["kind"] == "healthy" {
                ensure!(a == rows && b == 0, "Healthy corpus incomplete");
            }
            if status["kind"] == "fencing" {
                ensure!(a > 0 && b == rows, "Fencing corpus incomplete");
            }
        } else {
            ensure!(
                a == rows && load(&path.join("done-a.json"))?["acknowledged_keys"] == a,
                "Control corpus incomplete"
            );
        }
        require_completion(results, &name)?;
        declared.remove(&name);
        cases.push(name);
    }
    ensure!(
        declared.iter().all(|name| results
            .join("cases")
            .join(name)
            .join("storage-contract.json")
            .exists()),
        "Declared case missing from source inventory"
    );
    ensure!(prerequisite, "Missing passed native storage prerequisite");
    ensure!(!cases.is_empty(), "No acknowledged case to verify");
    Ok(cases)
}
pub fn prepare(root: &Path) -> Result<()> {
    let build = root.join(".build");
    directory(&build)?;
    directory_existing(&build)?;
    let source = root.join("kv-workload").canonicalize()?;
    ensure!(
        source
            == root
                .parent()
                .context("System root")?
                .join("writer-fencing/kv-workload")
                .canonicalize()?,
        "Unexpected workload source link"
    );
    let target = build.join("kv-workload");
    if target.try_exists()? {
        ensure!(
            fs::symlink_metadata(&target)?.file_type().is_dir()
                && target.canonicalize()?.parent() == Some(build.as_path())
                && !source.starts_with(&target)
                && !target.starts_with(&source),
            "Build destination escapes owned space or overlaps source"
        );
        fs::remove_dir_all(&target)?;
    }
    directory(&target)?;
    fn copy(src: &Path, dst: &Path) -> Result<()> {
        for path in entries(src)? {
            let name = path.file_name().unwrap();
            if ["target", ".git", ".build"].iter().any(|v| name == *v) {
                continue;
            }
            let output = dst.join(name);
            let kind = fs::symlink_metadata(&path)?.file_type();
            if kind.is_dir() {
                directory(&output)?;
                copy(&path, &output)?
            } else {
                ensure!(
                    kind.is_file(),
                    "Workload contains untracked link/non-regular input"
                );
                if fs::hard_link(&path, &output).is_err() {
                    fs::copy(&path, &output)?;
                }
            }
        }
        Ok(())
    }
    copy(&source, &target)?;
    let hashes = tree(&target)?;
    let manifest = hashes
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, hash)| format!("{}  {name}\n", hash.as_str().unwrap()))
        .collect::<String>();
    let output = build.join(format!("source-{}.sha256", unique()));
    seal(&output, manifest.as_bytes())?;
    Ok(())
}
pub struct Lock(File);
impl Lock {
    pub fn acquire(results: &Path) -> Result<Self> {
        directory(results)?;
        ensure!(
            !results.join("controller-lock").exists(),
            "Legacy controller lock remains; inspect pending operations before removing it"
        );
        let path = results.join("controller.lock");
        if path.exists() {
            regular(&path)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.try_lock()
            .context("Another controller owns this example")?;
        Ok(Self(file))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
pub fn integer(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .with_context(|| format!("Missing unsigned field {key}"))
}
pub fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("Missing string field {key}"))
}
pub fn refuse_link(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("Refuse linked evidence {}", path.display())
    }
    Ok(())
}

pub fn source_manifest(root: &Path) -> Result<Value> {
    let workload = workload_manifest(&tracked_workload(root)?)?;
    let mut controller = controller_manifest(&root.join("deployment-controller"))?;
    controller["../kv-workload/src/limits.rs"] = json!(string(&workload["src"], "limits.rs")?);
    let compiled: Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/controller-source.json"
    )))?;
    ensure!(
        controller == compiled,
        "Controller source inventory differs from compiled binary; rebuild it"
    );
    let mut result = json!({"controller":controller,"workload":workload,"deploy":tree(&root.join("deploy"))?,"config":tree(&root.join("config"))?});
    result["Makefile"] = json!(file_hash(&root.join("Makefile"))?);
    Ok(result)
}
pub fn receipt_case(results: &Path, name: &str, role: &str) -> Result<()> {
    run_name(name)?;
    let path = results.join("cases").join(name);
    directory_existing(&path)?;
    let fixture = load(&path.join("fixture.json"))?;
    ensure!(fixture["run"] == name, "Fixture identity differs");
    save(
        &results.join("case-receipts").join(format!("{name}.json")),
        &json!({"version":1,"run":name,"role":role,"fixture_sha256":file_hash(&path.join("fixture.json"))?}),
    )
}

pub fn journal_acknowledgements(path: &Path, actor: &str, rows: u64) -> Result<u64> {
    regular(path)?;
    let mut reader = BufReader::new(File::open(path)?);
    let mut invoked = std::collections::BTreeMap::new();
    let mut ack = std::collections::BTreeMap::new();
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        ensure!(
            line.ends_with('\n'),
            "Truncated stopped journal: {}",
            path.display()
        );
        ensure!(
            !line.trim_end_matches(['\r', '\n']).is_empty(),
            "Blank stopped journal record"
        );
        let record: Value = serde_json::from_str(&line)?;
        ensure!(record["actor"] == actor, "Journal actor identity differs");
        let outcome = string(&record, "outcome")?;
        ensure!(
            ["invoked", "ack", "error", "fenced"].contains(&outcome),
            "Unexpected journal outcome"
        );
        for item in record["items"].as_array().context("Journal items")? {
            let key = string(item, "key")?;
            let digest = string(item, "sha256")?;
            ensure!(
                crate::workload_limits::valid_key(key, actor, rows)
                    && digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "Invalid witness key/hash"
            );
            match outcome {
                "invoked" => {
                    ensure!(
                        invoked.insert(key.to_owned(), digest.to_owned()).is_none(),
                        "Duplicate invoked key"
                    );
                }
                "ack" => {
                    ensure!(
                        invoked.get(key).is_some_and(|v| v == digest)
                            && ack.insert(key.to_owned(), digest.to_owned()).is_none(),
                        "Duplicate ACK or ACK without matching intent"
                    );
                }
                _ => {}
            }
        }
        line.clear();
    }
    Ok(ack.len() as u64)
}

pub fn workload_manifest(root: &Path) -> Result<Value> {
    let mut result = json!({});
    for name in ["Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"] {
        result[name] = json!(file_hash(&root.join(name))?);
    }
    result["src"] = tree(&root.join("src"))?;
    Ok(result)
}

fn tracked_workload(root: &Path) -> Result<PathBuf> {
    let link = root.join("kv-workload");
    ensure!(
        fs::symlink_metadata(&link)?.file_type().is_symlink(),
        "Workload must be the tracked source link"
    );
    let workload = link.canonicalize()?;
    ensure!(
        workload
            == root
                .parent()
                .context("System root")?
                .join("writer-fencing/kv-workload")
                .canonicalize()?,
        "Unexpected workload source link"
    );
    Ok(workload)
}

/// Match the exact manifest embedded by the workload Dockerfile, rather than
/// accepting two workers merely because they run the same stale image.
pub fn require_workload_source(root: &Path, embedded: &str) -> Result<String> {
    let workload = tracked_workload(root)?;
    let mut files = ["Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let sources = entries(&workload.join("src"))?;
    for source in sources {
        if source.extension().is_some_and(|s| s == "rs") {
            regular(&source)?;
            files.push(format!(
                "src/{}",
                source
                    .file_name()
                    .context("Source filename")?
                    .to_str()
                    .context("Source filename UTF8")?
            ));
        }
    }
    ensure!(files.len() > 4, "Missing workload Rust source");
    let expected = files
        .into_iter()
        .map(|name| Ok(format!("{}  {name}\n", file_hash(&workload.join(&name))?)))
        .collect::<Result<String>>()?;
    ensure!(
        embedded.trim_end_matches('\n') == expected.trim_end_matches('\n'),
        "Runtime workload source differs from local tracked build inputs"
    );
    Ok(hash(expected))
}

pub fn controller_manifest(root: &Path) -> Result<Value> {
    let mut result = serde_json::Map::new();
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        result.insert(name.into(), json!(file_hash(&root.join(name))?));
    }
    for folder in ["src", "tests"] {
        for (name, digest) in tree(&root.join(folder))?
            .as_object()
            .context("Controller source tree")?
        {
            result.insert(format!("{folder}/{name}"), digest.clone());
        }
    }
    Ok(Value::Object(result))
}
pub fn publish(path: &Path, value: &Value) -> Result<()> {
    directory(path.parent().context("Report parent")?)?;
    if path.exists() {
        regular(path)?;
    }
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    let temporary = path
        .parent()
        .unwrap()
        .join(format!(".controller-report-{}", unique()));
    seal(&temporary, &bytes)?;
    fs::rename(&temporary, path)?;
    sync(path.parent().unwrap())
}

pub fn require_completion(results: &Path, name: &str) -> Result<()> {
    let receipt = results.join("case-receipts").join(format!("{name}.json"));
    if receipt.exists() {
        let value = load(&receipt)?;
        if matches!(value["role"].as_str(), Some("healthy" | "fencing")) {
            ensure!(value["version"] == 1, "Unknown case receipt version");
            ensure!(
                load(
                    &results
                        .join("cases")
                        .join(name)
                        .join("controller-complete.json")
                )?["passed"]
                    == true,
                "Controller completion missing after actor/measurement cleanup"
            );
        }
    }
    Ok(())
}
pub fn verify_stopped_case(path: &Path) -> Result<()> {
    let fixture = load(&path.join("fixture.json"))?;
    let rows = integer(&fixture, "rows")?;
    let status = load(&path.join("case-status.json"))?;
    ensure!(status["passed"] == true, "Failed case remains failed");
    if status["kind"] == "fencing" {
        ensure!(
            load(&path.join("fenced-a.json"))?["native_kind"] == "Closed(Fenced)",
            "Missing/invalid native fencing proof"
        );
    }
    let a = journal_acknowledgements(&path.join("a.jsonl"), "a", rows)?;
    let b = if status["kind"] == "fencing" || path.join("b.jsonl").exists() {
        journal_acknowledgements(&path.join("b.jsonl"), "b", rows)?
    } else {
        0
    };
    ensure!(
        status["a_acknowledged"] == a && status["b_acknowledged"] == b,
        "Final status differs from complete journal ACK counts"
    );
    ensure!(
        (status["kind"] == "healthy" && a == rows && b == 0)
            || (status["kind"] == "fencing" && a > 0 && b == rows),
        "Final corpus completeness differs from fixture"
    );
    Ok(())
}

pub fn validate_pre_input(path: &Path, status: &Value) -> Result<()> {
    ensure!(
        status["passed"] == false
            && status["pre_input_failure"] == true
            && read(&path.join("a.jsonl"))?.is_empty()
            && !path.join("opened-a.json").exists(),
        "Invalid pre-input failure classification"
    );
    Ok(())
}

pub fn private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)?;
    sync(path.parent().context("Private directory parent")?)
}
pub fn require_private_directory(path: &Path) -> Result<()> {
    directory_existing(path)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.uid() == unsafe { nix::libc::getuid() }
            && metadata.permissions().mode() & 0o777 == 0o700,
        "Archive is not a private owned directory"
    );
    Ok(())
}
pub fn valid_staging(path: &Path, expected: &[u8]) -> Result<bool> {
    regular(path)?;
    let metadata = fs::symlink_metadata(path)?;
    let name = path.file_name().context("Staging name")?.to_string_lossy();
    let fields = name
        .strip_prefix(".controller-")
        .unwrap_or("")
        .split('-')
        .collect::<Vec<_>>();
    Ok(fields.len() == 3
        && fields
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && metadata.uid() == unsafe { nix::libc::getuid() }
        && metadata.permissions().mode() & 0o777 == 0o600
        && expected.starts_with(&read(path)?))
}
