use crate::{
    Record, Result, load, require, save,
    workload::{ObjectMismatch, Store, body, number, record},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct FaultCase {
    id: String,
}

impl Store {
    pub async fn churn(&self) -> Result<Value> {
        let fixture: Vec<Record> = load(&self.root, "manifest")?.ok_or("missing manifest")?;
        require(!fixture.is_empty(), "empty churn fixture")?;
        let seconds = number("DURATION", 120, 30, 1800)?;
        self.run_churn(&crate::evidence::unique_name(), seconds, Some(&fixture))
            .await
    }

    pub async fn churn_writer(&self) -> Result<Value> {
        let case: FaultCase = load(&self.root, "case")?.ok_or("missing owned fault case")?;
        require(
            uuid::Uuid::parse_str(&case.id).is_ok_and(|id| id.simple().to_string() == case.id),
            "expected canonical fault case ID",
        )?;
        let seconds = number("DURATION", 600, 60, 1800)?;
        self.run_churn(&case.id, seconds, None).await
    }

    async fn run_churn(
        &self,
        run_id: &str,
        seconds: usize,
        readback: Option<&[Record]>,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(seconds as u64);
        let time = if readback.is_some() {
            monotonic
        } else {
            unix_seconds
        };
        for name in ["churn-run.json", "churn.json", "writer.json"] {
            match fs::symlink_metadata(self.root.join(name)) {
                Ok(_) => return Err(format!("churn evidence already exists: {name}").into()),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        let path = self.root.join("churn.jsonl");
        // Reserve the journal before publishing a run ID or issuing a PUT.
        let mut journal = fs::File::create_new(&path)
            .map_err(|error| format!("cannot create churn journal {}: {error}", path.display()))?;
        journal.sync_all()?;
        save(&self.root, "churn-run", &json!({"run_id":run_id}))?;
        let stop = self.root.join("stop-churn");
        let mut count = 0u64;
        while Instant::now() < deadline && !stop.exists() {
            let key = format!("churn/{run_id}/{count:08}");
            let version = count + 1;
            let data = body(&key, 32768, version);
            let value = record(&key, &data, version);
            append(
                &mut journal,
                &json!({"stage":"attempt","time":time()?,"object":value}),
            )?;
            let started = Instant::now();
            let put = self.put(&key, data, version).await;
            let seconds = started.elapsed().as_secs_f64();
            let mut result = json!({"stage":"ack","key":key,"time":time()?,"seconds":seconds});
            if let Err(error) = put {
                result["stage"] = json!("ambiguous");
                result["error"] = json!(error.to_string().chars().take(500).collect::<String>());
            }
            append(&mut journal, &result)?;
            if let Some(fixture) = readback {
                let expected = &fixture[count as usize % fixture.len()];
                let response = self.get(expected).await;
                let event = match response {
                    Ok(_) => json!({"stage":"get","time":time()?}),
                    Err(error) if error.is::<ObjectMismatch>() => {
                        append(
                            &mut journal,
                            &json!({
                                "stage":"wrong","key":expected.key,
                                "time":time()?,"error":error.to_string()
                            }),
                        )?;
                        return Err(error);
                    }
                    Err(error) => json!({
                        "stage":"get_error",
                        "time":time()?,
                        "error":error.to_string().chars().take(500).collect::<String>()
                    }),
                };
                append(&mut journal, &event)?;
            }
            count += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (name, report) = if readback.is_some() {
            ("churn", json!({"attempted_objects":count}))
        } else {
            (
                "writer",
                json!({"attempts":count,"stopped_by_controller":stop.exists()}),
            )
        };
        save(&self.root, name, &report)?;
        Ok(report)
    }
}

fn append(file: &mut fs::File, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

fn unix_seconds() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

/// Same CLOCK_MONOTONIC epoch as Python time.monotonic in the Linux lab.
fn monotonic() -> Result<f64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid writable timespec pointer and the platform's monotonic clock.
    require(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0,
        "clock_gettime failed",
    )?;
    Ok(time.tv_sec as f64 + time.tv_nsec as f64 / 1e9)
}
