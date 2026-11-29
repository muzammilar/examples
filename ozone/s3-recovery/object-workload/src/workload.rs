use crate::{
    corpus::{self, Fixture, Item, hash, save_new},
    storage::store,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use futures::TryStreamExt;
use hdrhistogram::Histogram;
use object_store::{ObjectStoreExt, path::Path};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Write,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

struct FinalCounters<'a>(&'a Fixture, &'a str);
impl Drop for FinalCounters<'_> {
    fn drop(&mut self) {
        let mut values = serde_json::Map::new();
        for name in ["cpu.stat", "memory.peak", "memory.events", "io.stat"] {
            values.insert(
                name.into(),
                match std::fs::read_to_string(format!("/sys/fs/cgroup/{name}")) {
                    Ok(value) => value.into(),
                    Err(e) => serde_json::json!({"unavailable":e.to_string()}),
                },
            );
        }
        if let Err(e) = save_new(
            self.0
                .directory()
                .join(format!("cgroup-{}-{}.json", self.1, corpus::timestamp_ns())),
            &values,
        ) {
            eprintln!("Resource capture: {e}");
        }
    }
}
fn latency(h: &Histogram<u64>) -> serde_json::Value {
    serde_json::json!({"unit":"us","count":h.len(),"min":h.min(),"max":h.max(),"mean":h.mean(),"p50":h.value_at_quantile(0.5),"p95":h.value_at_quantile(0.95),"p99":h.value_at_quantile(0.99),"p999":h.value_at_quantile(0.999)})
}
pub async fn writer(f: &Fixture, interval_ms: u64) -> Result<()> {
    let _counters = FinalCounters(f, "writer");
    let client = store()?;
    let mut journal = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(f.directory().join("writer.jsonl"))?;
    let mut timings = Histogram::<u64>::new(3)?;
    let mut errors = 0;
    let mut ack = 0;
    let began = Instant::now();
    let mut compression = Vec::new();
    let mut attempted_count = 0;
    for id in 0..f.objects {
        if id >= 32 && f.directory().join("stop-writer").exists() {
            break;
        }
        attempted_count += 1;
        let body = f.value(id, f.payload_bytes);
        let item = Item {
            key: f.key(id),
            bytes: body.len(),
            sha256: hash(&body),
        };
        if id < 2 {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
            encoder.write_all(&body)?;
            compression.push(serde_json::json!({"id":id,"raw_bytes":body.len(),"gzip6_bytes":encoder.finish()?.len(),"scope":"Source payload sample, not Ozone compression"}));
        }
        corpus::record(&mut journal, "invoked", &item, 0, None)?;
        let start = Instant::now();
        let result = timeout(
            Duration::from_secs(15),
            client.put(&Path::from(item.key.clone()), Bytes::from(body).into()),
        )
        .await;
        let us = start.elapsed().as_micros() as u64;
        let error = match result {
            Ok(Ok(_)) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(_) => Some("External PUT deadline; ambiguous outcome".into()),
        };
        if let Some(error) = error {
            errors += 1;
            corpus::record(&mut journal, "ambiguous", &item, us, Some(error))?;
        } else {
            ack += 1;
            timings.record(us.max(1))?;
            corpus::record(&mut journal, "ack", &item, us, None)?;
        }
        if id == 0 {
            ensure!(
                ack == 1,
                "Initial source PUT failed; healthy driver gate failed"
            );
            save_new(f.directory().join("writer-ready.json"), &true)?;
            let deadline = Instant::now() + Duration::from_secs(120);
            while !f.directory().join("release-writer").exists() {
                ensure!(Instant::now() < deadline, "Writer release deadline");
                sleep(Duration::from_millis(50)).await;
            }
        }
        sleep(Duration::from_millis(interval_ms)).await;
    }
    save_new(
        f.directory().join("writer-done.json"),
        &serde_json::json!({"attempted":attempted_count,"acknowledged":ack,"ambiguous":errors,"duration_s_including_gate":began.elapsed().as_secs_f64(),"successful_put_latency":latency(&timings),"source_compression_samples":compression}),
    )?;
    Ok(())
}
fn inventory(f: &Fixture) -> Result<(BTreeMap<String, Item>, BTreeMap<String, Item>)> {
    let mut ack = BTreeMap::new();
    let mut attempted = BTreeMap::new();
    for file in ["writer.jsonl", "multipart.jsonl"] {
        for row in corpus::tail(&f.directory().join(file), &mut 0)? {
            if row.outcome == "invoked" {
                attempted.insert(row.item.key.clone(), row.item.clone());
            }
            if row.outcome == "ack" {
                ack.insert(row.item.key.clone(), row.item);
            }
        }
    }
    Ok((ack, attempted))
}
pub async fn verify(f: &Fixture) -> Result<()> {
    let _counters = FinalCounters(f, "verify");
    let client = store()?;
    let (ack, attempted) = inventory(f)?;
    ensure!(!ack.is_empty(), "No durable source acknowledgements");
    let mut timings = Histogram::<u64>::new(3)?;
    let mut bytes = 0;
    for item in ack.values() {
        let start = Instant::now();
        let body = client
            .get(&Path::from(item.key.clone()))
            .await?
            .bytes()
            .await?;
        timings.record((start.elapsed().as_micros() as u64).max(1))?;
        ensure!(
            body.len() == item.bytes && hash(&body) == item.sha256,
            "Acknowledged body differs: {}",
            item.key
        );
        bytes += body.len();
    }
    let prefix = Path::from(format!("cases/{}/", f.run));
    let listed: Vec<_> = client.list(Some(&prefix)).try_collect().await?;
    let mut ambiguous_present = 0;
    for object in &listed {
        let key = object.location.as_ref();
        ensure!(attempted.contains_key(key), "Unexpected object {key}");
        if !ack.contains_key(key) {
            let body = client.get(&object.location).await?.bytes().await?;
            let expected = &attempted[key];
            ensure!(
                body.len() == expected.bytes && hash(&body) == expected.sha256,
                "Ambiguous object body differs"
            );
            ambiguous_present += 1;
        }
    }
    let keys: BTreeSet<_> = listed.iter().map(|o| o.location.as_ref()).collect();
    ensure!(keys.len() == listed.len(), "Duplicate listed object");
    ensure!(
        ack.keys().all(|k| keys.contains(k.as_str())),
        "List omitted acknowledged keys"
    );
    save_new(
        f.directory()
            .join(format!("verify-{}.json", corpus::timestamp_ns())),
        &serde_json::json!({"passed":true,"acknowledged":ack.len(),"acknowledged_bytes":bytes,"listed":listed.len(),"ambiguous_present":ambiguous_present,"missing":0,"mismatch":0,"get_latency":latency(&timings),"cache_scope":"Fresh process, previously written data; physical cold storage not established"}),
    )?;
    Ok(())
}
pub async fn watch(f: &Fixture) -> Result<()> {
    let _counters = FinalCounters(f, "live-reader");
    let client = store()?;
    let mut log = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(f.directory().join("live-reader.jsonl"))?;
    let mut offset = 0;
    let mut oldest = None;
    let mut recent = None;
    while !f.directory().join("stop-reader").exists() {
        for record in corpus::tail(&f.directory().join("writer.jsonl"), &mut offset)? {
            if record.outcome == "ack" {
                if oldest.is_none() {
                    oldest = Some(record.item.clone());
                }
                recent = Some(record.item);
            }
        }
        for (kind, item) in [("old", oldest.as_ref()), ("recent", recent.as_ref())] {
            if let Some(item) = item {
                let start = Instant::now();
                let mut row =
                    serde_json::json!({"at_ns":corpus::timestamp_ns(),"kind":kind,"key":item.key});
                let path = Path::from(item.key.clone());
                let result = async { client.get(&path).await?.bytes().await }.await;
                match result {
                    Ok(body) => {
                        ensure!(
                            body.len() == item.bytes && hash(&body) == item.sha256,
                            "Live body differs: {}",
                            item.key
                        );
                        row["result"] = "ok".into();
                        if !f.directory().join("reader-ready.json").exists() {
                            save_new(f.directory().join("reader-ready.json"), &true)?;
                        }
                    }
                    Err(object_store::Error::NotFound { .. }) => {
                        anyhow::bail!("Acknowledged key returned NotFound: {}", item.key)
                    }
                    Err(e) => {
                        row["result"] = "fail".into();
                        row["error"] = e.to_string().into();
                    }
                };
                row["latency_us"] = (start.elapsed().as_micros() as u64).into();
                writeln!(log, "{row}")?;
                log.sync_data()?;
            }
        }
        sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}
pub async fn multipart(f: &Fixture) -> Result<()> {
    let _counters = FinalCounters(f, "multipart");
    let client = store()?;
    let mut journal = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(f.directory().join("multipart.jsonl"))?;
    for id in 0..2 {
        let body = Bytes::from(f.value(id, 15 * 1024 * 1024));
        let item = Item {
            key: format!("cases/{}/multipart-{id}", f.run),
            bytes: body.len(),
            sha256: hash(&body),
        };
        corpus::record(&mut journal, "invoked", &item, 0, None)?;
        let start = Instant::now();
        let mut upload = client.put_multipart(&Path::from(item.key.clone())).await?;
        for part in 0..3 {
            upload
                .put_part(
                    body.slice(part * 5 * 1024 * 1024..(part + 1) * 5 * 1024 * 1024)
                        .into(),
                )
                .await?;
        }
        upload
            .complete()
            .await
            .context("MPU complete error remains ambiguous")?;
        corpus::record(
            &mut journal,
            "ack",
            &item,
            start.elapsed().as_micros() as u64,
            None,
        )?;
    }
    save_new(
        f.directory().join("multipart-done.json"),
        &serde_json::json!({"objects":2,"parts_per_object":3,"part_bytes":5*1024*1024,"acknowledged_bytes":30*1024*1024}),
    )?;
    Ok(())
}
