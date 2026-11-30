use crate::{
    corpus::{hash, save_new, Fixture},
    storage::store,
    witness::{self, Item, Witness},
};
use anyhow::{ensure, Context, Result};
use hdrhistogram::Histogram;
use slatedb::{
    config::{CompressionCodec, DbReaderOptions, Settings},
    CloseReason, Db, DbReader, DbReaderMode, ErrorKind, WriteBatch,
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

const MAX_UNFLUSHED_BYTES: usize = 64 * 1024 * 1024;

// Capture final native counters too: polling can miss short-lived actors.
struct FinalCounters<'a>(&'a Fixture, String);
impl Drop for FinalCounters<'_> {
    fn drop(&mut self) {
        let mut counters = serde_json::Map::new();
        for name in ["cpu.stat", "memory.peak", "memory.events", "io.stat"] {
            counters.insert(
                name.into(),
                match std::fs::read_to_string(format!("/sys/fs/cgroup/{name}")) {
                    Ok(value) => serde_json::Value::String(value),
                    Err(error) => serde_json::json!({"unavailable":error.to_string()}),
                },
            );
        }
        if let Err(error) = save_new(
            self.0.directory().join(format!(
                "cgroup-{}-{}.json",
                self.1,
                crate::corpus::timestamp_ns()
            )),
            &counters,
        ) {
            eprintln!("Final resource capture failed: {error}");
        }
    }
}

async fn database(f: &Fixture) -> Result<Db> {
    let settings = Settings {
        flush_interval: Some(Duration::from_millis(20)),
        manifest_poll_interval: Duration::from_millis(200),
        l0_sst_size_bytes: 8 * 1024 * 1024,
        max_unflushed_bytes: MAX_UNFLUSHED_BYTES,
        compression_codec: Some(CompressionCodec::Lz4),
        object_store_max_retries: Some(2),
        ..Default::default()
    };
    Ok(timeout(
        Duration::from_secs(60),
        Db::builder(format!("db/{}", f.run), store()?)
            .with_settings(settings)
            .build(),
    )
    .await??)
}
async fn reader(f: &Fixture) -> Result<DbReader> {
    let options = DbReaderOptions {
        manifest_poll_interval: Duration::from_millis(200),
        checkpoint_lifetime: Duration::from_secs(60),
        object_store_max_retries: Some(2),
        ..Default::default()
    };
    Ok(timeout(
        Duration::from_secs(60),
        DbReader::open(
            format!("db/{}", f.run),
            store()?,
            DbReaderMode::ManagedCheckpoint,
            options,
        ),
    )
    .await??)
}
fn latency(h: &Histogram<u64>, unit: &str) -> serde_json::Value {
    serde_json::json!({"unit":unit, "count":h.len(), "min":h.min(), "mean":h.mean(), "max":h.max(), "p50":h.value_at_quantile(0.5), "p95":h.value_at_quantile(0.95), "p99":h.value_at_quantile(0.99), "p999":h.value_at_quantile(0.999)})
}
pub async fn writer(f: &Fixture, actor: &str, stay_open: bool) -> Result<()> {
    ensure!(matches!(actor, "a" | "b"), "Unknown actor");
    crate::limits::validate(f.rows, f.payload_bytes, f.batch_size)?;
    let _counters = FinalCounters(f, format!("writer-{actor}"));
    let mut journal = Witness::create(f, actor)?;
    let db = database(f).await?;
    save_new(
        f.directory().join(format!("opened-{actor}.json")),
        &serde_json::json!({"actor":actor,"opened_at_ns":crate::corpus::timestamp_ns(),"slatedb":"0.18.1","compression":"Lz4","wal_flush_ms":20,"manifest_poll_ms":200,"max_unflushed_bytes":MAX_UNFLUSHED_BYTES}),
    )?;
    let mut timings = Histogram::<u64>::new(3)?;
    let began = Instant::now();
    let mut id = 0;
    while id < f.rows {
        if f.directory().join(format!("stop-{actor}")).exists() {
            break;
        }
        let mut batch = WriteBatch::new();
        let mut items = Vec::new();
        for i in id..id.saturating_add(f.batch_size).min(f.rows) {
            let key = f.key(actor, i);
            let value = f.value(actor, i);
            items.push(Item {
                key: key.clone(),
                sha256: hash(&value),
            });
            batch.put(key, value);
        }
        journal.record(actor, "invoked", items.clone(), 0, None)?;
        let start = Instant::now();
        let operation = timeout(Duration::from_secs(30), async {
            let handle = db.write(batch).await?;
            handle.await_durable().await
        })
        .await
        .context("Durable mutation deadline: outcome remains ambiguous")?;
        let us = start.elapsed().as_micros() as u64;
        if let Err(error) = operation {
            let fenced = error.kind() == ErrorKind::Closed(CloseReason::Fenced);
            journal.record(
                actor,
                if fenced { "fenced" } else { "error" },
                items,
                us,
                Some(error.to_string()),
            )?;
            ensure!(
                fenced && f.directory().join("expect-fenced-a").exists() && actor == "a",
                "Unexpected native write error: {error}"
            );
            save_new(
                f.directory().join("fenced-a.json"),
                &serde_json::json!({"native_kind":"Closed(Fenced)","error":error.to_string(),"elapsed_us":us}),
            )?;
            return Ok(());
        }
        timings.record(us.max(1))?;
        journal.record(actor, "ack", items.clone(), us, None)?;
        let first = &items[0];
        let local = db.get(&first.key).await;
        if let Err(ref error) = local {
            if error.kind() == ErrorKind::Closed(CloseReason::Fenced)
                && actor == "a"
                && f.directory().join("expect-fenced-a").exists()
            {
                journal.record(actor, "fenced", Vec::new(), 0, Some(error.to_string()))?;
                save_new(
                    f.directory().join("fenced-a.json"),
                    &serde_json::json!({"native_kind":"Closed(Fenced)","operation":"writer-local-read","error":error.to_string()}),
                )?;
                return Ok(());
            }
        }
        let body = local?.context("Missing writer-local readback")?;
        ensure!(hash(&body) == first.sha256, "Writer-local value mismatch");
        id += items.len() as u64;
    }
    save_new(
        f.directory().join(format!("done-{actor}.json")),
        &serde_json::json!({"acknowledged_keys":id,"duration_s":began.elapsed().as_secs_f64(),"durable_batch_latency":latency(&timings,"us")}),
    )?;
    while stay_open && !f.directory().join(format!("stop-{actor}")).exists() {
        sleep(Duration::from_millis(100)).await;
    }
    db.close().await?;
    Ok(())
}
pub async fn verify(f: &Fixture, report_name: &str) -> Result<serde_json::Value> {
    let _counters = FinalCounters(f, "verify".into());
    let (ack, attempted) = witness::inventory(f)?;
    ensure!(!ack.is_empty(), "No durable acknowledgements to verify");
    let db = reader(f).await?;
    let start = Instant::now();
    let mut scan = db.scan(..).await?;
    let mut seen = BTreeSet::new();
    let mut ambiguous_present = 0;
    while let Some(row) = scan.next().await? {
        let key = std::str::from_utf8(&row.key)?.to_owned();
        let expected = attempted.get(&key).context("Unexpected stored key")?;
        ensure!(
            hash(&row.value) == *expected,
            "Stored body mismatch for {key}"
        );
        ensure!(seen.insert(key.clone()), "Duplicate scanned key");
        if !ack.contains_key(&key) {
            ambiguous_present += 1;
        }
    }
    let missing: Vec<_> = ack
        .keys()
        .filter(|k| !seen.contains(*k))
        .take(20)
        .cloned()
        .collect();
    let mut cold = Histogram::<u64>::new(3)?;
    let mut warm = Histogram::<u64>::new(3)?;
    for (pass, h) in [&mut cold, &mut warm].into_iter().enumerate() {
        for (key, expected) in ack.iter().take(1000) {
            let t = Instant::now();
            let body = db.get(key).await?.context("Missing point read")?;
            h.record((t.elapsed().as_nanos() as u64).max(1))?;
            ensure!(
                hash(&body) == *expected,
                "Point read mismatch in pass {pass}"
            );
        }
    }
    db.close().await?;
    let result = serde_json::json!({"acknowledged":ack.len(),"stored_keys":seen.len(),"ambiguous_present":ambiguous_present,"missing_ack_sample":missing,"passed":missing.is_empty(),"full_scan_and_point_verify_s":start.elapsed().as_secs_f64(),"first_point_pass_ns":latency(&cold,"ns"),"repeated_point_pass_ns":latency(&warm,"ns"),"cache_scope":"Fresh reader, after its full scan; first/repeated point accesses, not physical cold storage", "logical_ack_value_bytes":ack.len()*f.payload_bytes});
    save_new(f.directory().join(report_name), &result)?;
    ensure!(missing.is_empty(), "Missing acknowledged keys: {missing:?}");
    Ok(result)
}
pub async fn watch(f: &Fixture) -> Result<()> {
    let _counters = FinalCounters(f, "live-reader".into());
    let db = reader(f).await?;
    let mut log = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(f.directory().join("live-reader.jsonl"))?;
    use std::io::Write;
    let mut offsets = [0, 0];
    let mut oldest = None;
    let mut recent = None;
    let mut latest_stamp = 0;
    while !f.directory().join("stop-reader").exists() {
        for (n, actor) in ["a", "b"].iter().enumerate() {
            witness::tail(
                &f.directory().join(format!("{actor}.jsonl")),
                &mut offsets[n],
                |record| {
                    if record.outcome == "ack" {
                        if oldest.is_none() {
                            oldest = record.items.first().cloned();
                        }
                        if record.at_ns > latest_stamp {
                            recent = record.items.into_iter().last();
                            latest_stamp = record.at_ns;
                        }
                    }
                    Ok(())
                },
            )?;
        }
        for (kind, item) in [("old", oldest.as_ref()), ("recent", recent.as_ref())] {
            if let Some(item) = item {
                let start = Instant::now();
                let actual = db.get(&item.key).await?;
                if let Some(body) = &actual {
                    ensure!(hash(body) == item.sha256, "Live reader body mismatch");
                    if item.key.starts_with("data/b/")
                        && !f.directory().join("reader-b-visible.json").exists()
                    {
                        save_new(f.directory().join("reader-b-visible.json"), &true)?;
                    }
                    if !f.directory().join("reader-visible.json").exists() {
                        save_new(f.directory().join("reader-visible.json"), &true)?;
                    }
                }
                writeln!(
                    log,
                    "{}",
                    serde_json::json!({"at_ns":crate::corpus::timestamp_ns(),"kind":kind,"key":item.key,"visible":actual.is_some(),"latency_ns":start.elapsed().as_nanos()})
                )?;
                log.flush()?;
            }
        }
        sleep(Duration::from_millis(200)).await;
    }
    db.close().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_native_batch_fails_before_opening_a_writer() {
        let fixture = Fixture {
            run: "run-0".into(),
            rows: 100_000,
            payload_bytes: 1024,
            batch_size: 100_000,
            seed: 0,
            schema: "test".into(),
        };
        let error = writer(&fixture, "a", false).await.unwrap_err();
        assert!(error.to_string().contains("writer memory budget"));
    }
}
