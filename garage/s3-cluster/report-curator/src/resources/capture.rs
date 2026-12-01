//! Frozen regular-file reads for saved resource receipts and native recovery proofs.
use crate::invalid;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
type Result<T> = io::Result<T>;

pub(crate) fn stamp(meta: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}
pub(crate) fn unlinked(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if fs::symlink_metadata(p)?.is_symlink() {
            return Err(invalid("Linked native evidence path"));
        }
    }
    Ok(())
}
pub(crate) struct Capture {
    path: PathBuf,
    meta: fs::Metadata,
    pub(crate) value: Value,
    pub(crate) sha: String,
}
impl Capture {
    pub(crate) fn read_limited(path: PathBuf, limit: u64) -> Result<Self> {
        unlinked(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            return Err(invalid("Expected regular native capture"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if stamp(&file.metadata()?) != stamp(&meta) {
            return Err(invalid("Native capture changed before reading"));
        }
        let mut bytes = Vec::new();
        (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(invalid("Oversized native capture"));
        }
        let value = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let result = Self {
            path,
            meta,
            value,
            sha: format!("{:x}", Sha256::digest(&bytes)),
        };
        if stamp(&file.metadata()?) != stamp(&result.meta) {
            return Err(invalid("Native capture changed during reading"));
        }
        result.unchanged()?;
        Ok(result)
    }
    pub(crate) fn unchanged(&self) -> Result<()> {
        unlinked(&self.path)?;
        if stamp(&fs::symlink_metadata(&self.path)?) != stamp(&self.meta) {
            return Err(invalid("Native captures changed during validation"));
        }
        Ok(())
    }
}
