use anyhow::{ensure, Result};

// Reserve 320 MiB of the 768 MiB verifier limit for two actors' witness keys.
// At an estimated 640 bytes per key across all indexes, 250,000 rows per actor
// use about 305 MiB. SlateDB and temporary allocations use the remaining budget.
pub const MAX_ROWS: u64 = 250_000;
const BATCH_BUDGET: u64 = 32 * 1024 * 1024;
const ENTRY_OVERHEAD: u64 = 512;

pub fn validate(rows: u64, payload_bytes: usize, batch: u64) -> Result<()> {
    ensure!(
        (1..=MAX_ROWS).contains(&rows),
        "ROWS must be in 1..={MAX_ROWS} for the verifier memory budget"
    );
    ensure!(
        (64..=1024 * 1024).contains(&payload_bytes),
        "Payload must be 64 bytes to 1 MiB"
    );
    ensure!(
        (1..=rows).contains(&batch),
        "BATCH_SIZE must be in 1..=ROWS"
    );
    let max_batch = BATCH_BUDGET / (payload_bytes as u64 + ENTRY_OVERHEAD);
    ensure!(batch <= max_batch, "BATCH_SIZE must be at most {max_batch} at {payload_bytes} bytes per value for the writer memory budget");
    Ok(())
}

pub fn valid_key(key: &str, actor: &str, rows: u64) -> bool {
    let Some((owner, id)) = key
        .strip_prefix("data/")
        .and_then(|key| key.split_once('/'))
    else {
        return false;
    };
    owner == actor
        && id.len() == 16
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && u64::from_str_radix(id, 16).is_ok_and(|id| id < rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_writer_and_verifier_budgets_before_input() {
        assert!(validate(100_000, 1024, 128).is_ok());
        assert!(validate(MAX_ROWS, 1024, 21_845).is_ok());
        assert!(validate(MAX_ROWS, 1024, 21_846).is_err());
        assert!(validate(MAX_ROWS + 1, 1024, 128).is_err());
        assert!(validate(1_000_000, 1024, 1_000_000).is_err());
        assert!(validate(100, 1024 * 1024, 31).is_ok());
        assert!(validate(100, 1024 * 1024, 32).is_err());
        assert!(validate(10, 1024, 11).is_err());
        assert!(validate(10, usize::MAX, u64::MAX).is_err());
    }

    #[test]
    fn keys_must_be_canonical_and_within_the_actor_corpus() {
        assert!(valid_key("data/a/000000000000000a", "a", 11));
        assert!(!valid_key("data/a/000000000000000a", "a", 10));
        assert!(!valid_key("data/b/000000000000000a", "a", 11));
        assert!(!valid_key("data/a/000000000000000A", "a", 11));
        assert!(!valid_key("data/a/a", "a", 11));
    }
}
