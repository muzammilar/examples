//! Byte-integrity workloads and native audits for isolated S3 labs.
mod churn;
mod correctness;
mod evidence;
mod physical;
pub mod publication;
pub mod rustfs_admin;
pub mod seaweed_bytes;
mod telemetry;
pub mod workload;

pub use evidence::{Record, archive_oracles, expected, load, save, sha256};
pub use physical::{garage_audit, rustfs_audit};
pub use telemetry::{LocalHttp, proxy_report, seaweed_audit, seaweed_placement};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub fn require(ok: bool, message: impl Into<String>) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into().into())
    }
}
