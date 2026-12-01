//! Check a fenced plaintext export without extracting its tar members.

use super::{JSON_LIMIT, field, integer, invalid, parse, read_lines, string};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

struct Plan {
    directories: Vec<String>,
    locks: Vec<String>,
    files: BTreeMap<String, u64>,
    metadata_sha: String,
}

fn hex_id(name: &str) -> bool {
    name.len() == 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn open_evidence(root: &Path, path: &Path) -> io::Result<File> {
    if !root.is_absolute()
        || root.canonicalize()? != root
        || path == root
        || !path.starts_with(root)
        || path.canonicalize()? != path
    {
        return Err(invalid("Logical copy input is outside its owned results"));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("Expected a regular logical copy input"));
    }
    Ok(file)
}

fn read_plan(file: &File, metadata: &Path, request: &Value) -> io::Result<Plan> {
    let mut raw = Vec::new();
    file.take(JSON_LIMIT as u64 + 1).read_to_end(&mut raw)?;
    if raw.len() > JSON_LIMIT {
        return Err(invalid("Oversized logical copy metadata"));
    }
    let dump = parse(&raw, metadata)?;
    super::audit::validate_identity(&dump, request)?;
    let tree = field(&dump, "FSTree")?;
    if string(field(tree, "attr")?, "type")? != "directory" {
        return Err(invalid("Expected the native filesystem root directory"));
    }
    let entries = field(tree, "entries")?
        .as_object()
        .ok_or_else(|| invalid("Invalid filesystem metadata tree"))?;
    let runs = field(request, "runs")?
        .as_array()
        .ok_or_else(|| invalid("Missing logical copy run list"))?;
    let mut directories = Vec::new();
    let mut seen = BTreeSet::new();
    let mut files = BTreeMap::new();
    for value in runs {
        let run = value
            .as_str()
            .filter(|name| hex_id(name))
            .ok_or_else(|| invalid("Invalid logical copy run identity"))?;
        if !seen.insert(run) {
            return Err(invalid("Duplicate logical copy run"));
        }
        let directory = entries
            .get(run)
            .ok_or_else(|| invalid("Missing run in metadata"))?;
        if string(field(directory, "attr")?, "type")? != "directory" {
            return Err(invalid("Backup run is not a directory"));
        }
        directories.push(run.into());
        if let Some(children) = directory.get("entries").filter(|value| !value.is_null()) {
            let children = children
                .as_object()
                .ok_or_else(|| invalid("Invalid run entries"))?;
            for (name, child) in children {
                let attr = field(child, "attr")?;
                if name.contains('\0')
                    || Path::new(name).file_name().and_then(|name| name.to_str())
                        != Some(name.as_str())
                    || string(attr, "type")? != "regular"
                {
                    return Err(invalid("Unexpected logical backup entry"));
                }
                files.insert(format!("{run}/{name}"), integer(attr, "length")?);
            }
        }
    }
    let mut locks = Vec::new();
    for (name, entry) in entries {
        if let Some(id) = name.strip_suffix(".lock").filter(|id| hex_id(id)) {
            let attr = field(entry, "attr")?;
            if string(attr, "type")? != "regular" || integer(attr, "length")? != 0 {
                return Err(invalid(format!("Invalid lock file for {id}")));
            }
            locks.push(name.clone());
            files.insert(name.clone(), 0);
        }
    }
    if directories.is_empty() && locks.is_empty() {
        return Err(invalid("Logical copy has no selected entries"));
    }
    Ok(Plan {
        directories,
        locks,
        files,
        metadata_sha: format!("{:x}", Sha256::digest(raw)),
    })
}

pub fn plan(root: &Path, metadata: &Path, request: &Value) -> io::Result<Value> {
    let plan = read_plan(&open_evidence(root, metadata)?, metadata, request)?;
    Ok(json!({
        "directories": plan.directories,
        "locks": plan.locks,
        "metadata_sha256": plan.metadata_sha,
    }))
}

fn stamp(info: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        info.dev(),
        info.ino(),
        info.len(),
        info.mtime(),
        info.mtime_nsec(),
        info.ctime(),
        info.ctime_nsec(),
    )
}

fn archive_files(file: &mut File, plan: &Plan) -> io::Result<BTreeMap<String, Value>> {
    let mut archive = tar::Archive::new(file);
    let mut directories = BTreeSet::new();
    let mut observed = BTreeMap::new();
    for member in archive.entries()? {
        let mut member = member?;
        let path = member.path()?.into_owned();
        let name = path
            .to_str()
            .ok_or_else(|| invalid("Invalid logical archive path encoding"))?;
        let kind = member.header().entry_type();
        if kind.is_dir() {
            let name = name.trim_end_matches('/');
            if !plan.directories.iter().any(|expected| expected == name)
                || !directories.insert(name.to_owned())
            {
                return Err(invalid("Unexpected or duplicate logical archive directory"));
            }
            continue;
        }
        let expected = plan.files.get(name).copied();
        if !kind.is_file() || expected != Some(member.size()) || observed.contains_key(name) {
            return Err(invalid(
                "Unexpected, duplicate or changed logical archive member",
            ));
        }
        let mut digest = Sha256::new();
        let bytes = io::copy(&mut member, &mut digest)?;
        if Some(bytes) != expected {
            return Err(invalid("Truncated logical archive member"));
        }
        observed.insert(
            name.to_owned(),
            json!({"bytes": bytes, "sha256": format!("{:x}", digest.finalize())}),
        );
    }
    if observed.len() != plan.files.len() || directories.len() != plan.directories.len() {
        return Err(invalid("Incomplete logical archive"));
    }
    Ok(observed)
}

pub fn verify(root: &Path, archive: &Path, metadata: &Path, request: &Value) -> io::Result<Value> {
    if archive.file_name().and_then(|name| name.to_str()) != Some("logical-files.tar")
        || archive.parent() != metadata.parent()
    {
        return Err(invalid(
            "Archive and metadata must belong to the same backup case",
        ));
    }
    let metadata_file = open_evidence(root, metadata)?;
    let metadata_before = stamp(&metadata_file.metadata()?);
    let plan = read_plan(&metadata_file, metadata, request)?;
    if plan.metadata_sha != string(request, "metadata_sha256")? {
        return Err(invalid(
            "Logical copy metadata changed after export planning",
        ));
    }
    let mut file = open_evidence(root, archive)?;
    let before = stamp(&file.metadata()?);
    let observed = archive_files(&mut file, &plan)?;
    file.rewind()?;
    let mut digest = Sha256::new();
    let archive_size = io::copy(&mut file, &mut digest)?;
    if archive_size != before.2
        || stamp(&file.metadata()?) != before
        || stamp(&open_evidence(root, archive)?.metadata()?) != before
    {
        return Err(invalid("Logical archive changed during verification"));
    }

    let journals = root.join("journals");
    let mut checked_journals = Vec::new();
    for run in &plan.directories {
        let path = journals.join(format!("{run}.jsonl"));
        let journal = open_evidence(root, &path)?;
        let before = stamp(&journal.metadata()?);
        read_lines(&journal, &path, |line| {
            if !line.ends_with(b"\n") {
                return Err(invalid("Incomplete logical copy witness record"));
            }
            let row = parse(line, &path)?;
            if string(&row, "event")? == "ack" {
                let name = format!("{run}/{}", integer(&row, "sequence")?);
                let copied = observed
                    .get(&name)
                    .ok_or_else(|| invalid("Missing archived ACK file"))?;
                if integer(copied, "bytes")? != integer(&row, "bytes")?
                    || string(copied, "sha256")? != string(&row, "sha256")?
                {
                    return Err(invalid("Archived ACK body differs from witness"));
                }
            }
            Ok(())
        })?;
        if stamp(&journal.metadata()?) != before {
            return Err(invalid("Logical copy witness changed during verification"));
        }
        checked_journals.push((path, before));
    }
    for (path, before) in checked_journals {
        if stamp(&open_evidence(root, &path)?.metadata()?) != before {
            return Err(invalid("Logical copy witness changed during verification"));
        }
    }
    if stamp(&file.metadata()?) != before
        || stamp(&open_evidence(root, archive)?.metadata()?) != before
        || stamp(&metadata_file.metadata()?) != metadata_before
        || stamp(&open_evidence(root, metadata)?.metadata()?) != metadata_before
    {
        return Err(invalid(
            "Logical archive or metadata changed during witness verification",
        ));
    }
    let logical_bytes = plan.files.values().try_fold(0u64, |sum, value| {
        sum.checked_add(*value)
            .ok_or_else(|| invalid("Logical archive size overflow"))
    })?;
    Ok(json!({
        "files": observed,
        "receipt": {
            "passed": true,
            "files": observed.len(),
            "logical_bytes": logical_bytes,
            "archive_bytes": archive_size,
            "archive_sha256": format!("{:x}", digest.finalize()),
            "metadata_file": metadata.file_name().and_then(|name|name.to_str()),
            "metadata_sha256": plan.metadata_sha,
            "limitation":"Fenced plaintext logical evidence copy; native restore and object-orphan coverage not tested",
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;

    const RUN: &str = "0123456789abcdef0123456789abcdef";
    const BODY: &[u8] = b"the witnessed body";

    fn backup_case(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, Value) {
        let case = root.join("backup-control");
        fs::create_dir(&case).unwrap();
        fs::create_dir(root.join("journals")).unwrap();
        let archive = case.join("logical-files.tar");
        let metadata = case.join("metadata.json");
        let dump = json!({
            "Setting":{"UUID":"owned-uuid","Name":"juicefs-lab","Storage":"s3",
                       "Bucket":"http://s3:8333/juicefs","Compression":"none"},
            "FSTree":{"attr":{"type":"directory"},
                "entries":{(RUN):{"attr":{"type":"directory"},
                    "entries":{"0":{"attr":{"type":"regular","length":BODY.len()}},
                               ".1.tmp":{"attr":{"type":"regular","length":3}}}}}}
        });
        fs::write(&metadata, dump.to_string()).unwrap();
        let ack = json!({"event":"ack","sequence":0,"bytes":BODY.len(),
                         "sha256":format!("{:x}",Sha256::digest(BODY))});
        fs::write(
            root.join("journals").join(format!("{RUN}.jsonl")),
            format!("{ack}\n"),
        )
        .unwrap();
        let mut request = json!({"uuid":"owned-uuid","runs":[RUN]});
        request["metadata_sha256"] =
            plan(root, &metadata, &request).unwrap()["metadata_sha256"].clone();
        (archive, metadata, request)
    }

    fn write_archive(path: &Path, data: &[u8], include_directory: bool, duplicate: bool) {
        let mut tar = tar::Builder::new(File::create(path).unwrap());
        let mut append = |name: String, kind, bytes: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_mode(0o600);
            header.set_size(bytes.len() as u64);
            tar.append_data(&mut header, name, Cursor::new(bytes))
                .unwrap();
        };
        if include_directory {
            append(RUN.into(), tar::EntryType::Directory, &[]);
        }
        append(format!("{RUN}/0"), tar::EntryType::Regular, data);
        append(format!("{RUN}/.1.tmp"), tar::EntryType::Regular, b"tmp");
        if duplicate {
            append(format!("{RUN}/0"), tar::EntryType::Regular, data);
        }
        tar.finish().unwrap();
    }

    #[test]
    fn verifies_archive_and_unacknowledged_temp_file_without_extracting() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (archive, metadata, request) = backup_case(&root);
        write_archive(&archive, BODY, true, false);
        let report = verify(&root, &archive, &metadata, &request).unwrap();
        assert_eq!(report["receipt"]["files"], 2);
        assert_eq!(report["files"][format!("{RUN}/.1.tmp")]["bytes"], 3);
        assert_eq!(
            report["receipt"]["archive_sha256"],
            format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()))
        );
        assert!(!root.join(RUN).exists());
    }

    #[test]
    fn rejects_wrong_ack_bytes_missing_directory_and_duplicate_member() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (archive, metadata, request) = backup_case(&root);
        for (bytes, directory, duplicate) in [
            (vec![0; BODY.len()], true, false),
            (BODY.to_vec(), false, false),
            (BODY.to_vec(), true, true),
        ] {
            write_archive(&archive, &bytes, directory, duplicate);
            assert!(verify(&root, &archive, &metadata, &request).is_err());
        }
    }

    #[test]
    fn regular_member_cannot_alias_a_directory_terminated_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (archive, metadata, request) = backup_case(&root);
        write_archive(&archive, BODY, true, false);
        let mut bytes = fs::read(&archive).unwrap();
        let block = &mut bytes[512..1024];
        let mut header = tar::Header::from_byte_slice(block).clone();
        let name = &mut header.as_gnu_mut().unwrap().name;
        let end = name.iter().position(|byte| *byte == 0).unwrap();
        name[end] = b'/';
        header.set_cksum();
        block.copy_from_slice(header.as_bytes());
        fs::write(&archive, bytes).unwrap();
        assert!(verify(&root, &archive, &metadata, &request).is_err());
    }

    #[test]
    fn rejects_changed_metadata_linked_archive_and_partial_witness() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (archive, metadata, request) = backup_case(&root);
        write_archive(&archive, BODY, true, false);
        let original = fs::read(&metadata).unwrap();
        let mut changed = original.clone();
        changed.push(b' ');
        fs::write(&metadata, changed).unwrap();
        assert!(verify(&root, &archive, &metadata, &request).is_err());
        fs::write(&metadata, original).unwrap();
        let linked = archive.with_file_name("other.tar");
        fs::rename(&archive, &linked).unwrap();
        std::os::unix::fs::symlink(&linked, &archive).unwrap();
        assert!(verify(&root, &archive, &metadata, &request).is_err());
        fs::remove_file(&archive).unwrap();
        fs::rename(&linked, &archive).unwrap();
        let witness = root.join("journals").join(format!("{RUN}.jsonl"));
        let complete = fs::read_to_string(&witness).unwrap();
        fs::write(&witness, complete.trim_end()).unwrap();
        assert!(verify(&root, &archive, &metadata, &request).is_err());
    }
}
