//! RustFS admin requests signed by AWS's maintained SigV4 implementation.
use crate::{Result, require, save, workload::local_endpoint};
use aws_sdk_s3::config::Credentials;
use aws_sigv4::{
    http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    },
    sign::v4,
};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::Path,
    time::{Duration, Instant, SystemTime},
};
fn post(client: &reqwest::blocking::Client, endpoint: &str, token: Option<&str>) -> Result<Value> {
    local_endpoint(endpoint)?;
    require(
        endpoint == "http://s3:9000",
        "RustFS admin requires the owned proxy endpoint",
    )?;
    let mut url = reqwest::Url::parse(&format!("{endpoint}/rustfs/admin/v3/heal/lab-objects"))?;
    let data = if let Some(token) = token {
        url.query_pairs_mut().append_pair("clientToken", token);
        Vec::new()
    } else {
        serde_json::to_vec(
            &json!({"recursive":true,"dryRun":false,"remove":false,"recreate":false,"scanMode":2,"updateParity":false,"nolock":false,"readRepair":false}),
        )?
    };
    let identity = Credentials::new(
        "GK0123456789abcdef01234567",
        "local-only-object-storage-secret-key",
        None,
        None,
        "isolated-object-storage-lab",
    )
    .into();
    let mut settings = SigningSettings::default();
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("us-east-1")
        .name("s3")
        .time(SystemTime::now())
        .settings(settings)
        .build()?
        .into();
    let request = SignableRequest::new(
        "POST",
        url.as_str(),
        [("content-type", "application/json")].into_iter(),
        SignableBody::Bytes(&data),
    )?;
    let (instructions, _) = sign(request, &params)?.into_parts();
    require(
        instructions.params().is_empty(),
        "unexpected query signing instructions",
    )?;
    let mut request = client
        .post(url)
        .header("content-type", "application/json")
        .body(data);
    for (name, value) in instructions.headers() {
        request = request.header(name, value);
    }
    let response = request.send()?.error_for_status()?;
    require(
        !response.status().is_redirection(),
        "admin redirect refused",
    )?;
    let mut bytes = Vec::new();
    response
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    require(
        bytes.len() <= 16 * 1024 * 1024,
        "admin response exceeds 16 MiB",
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}
pub fn check_outcome(result: &Value) -> Result<bool> {
    let execution = &result["outcome"]["execution"];
    match execution["state"].as_str() {
        Some("completed") => {
            let counters = &result["outcome"]["counters"];
            require(
                ["unknown", "failed", "skipped"]
                    .into_iter()
                    .all(|k| counters[k] == 0)
                    && counters["overflowed"] == false,
                format!("heal lacks verified coverage: {counters}"),
            )?;
            require(
                result["outcome"]["coverage"] == "complete",
                "heal completed with partial coverage",
            )?;
            Ok(true)
        }
        Some("failed" | "completed_with_errors" | "aborted" | "cancelled") => {
            Err(format!("native heal failed: {result}").into())
        }
        _ => Ok(false),
    }
}
pub fn heal(root: &Path) -> Result<Value> {
    let endpoint = std::env::var("S3_ENDPOINT")?;
    local_endpoint(&endpoint)?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;
    let started = post(&client, &endpoint, None)?;
    save(root, "heal-start", &started)?;
    println!("{started}");
    let token = started["clientToken"]
        .as_str()
        .ok_or("heal start lacks client token")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(900) {
        let result = post(&client, &endpoint, Some(token))?;
        save(root, "heal-status", &result)?;
        println!(
            "{}",
            json!({"summary":result["summary"], "execution":result["outcome"]["execution"], "coverage":result["outcome"]["coverage"]})
        );
        if check_outcome(&result)? {
            return Ok(result);
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Err("native heal timeout".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_requires_full_coverage() {
        let passed = json!({"outcome":{"execution":{"state":"completed"},"coverage":"complete","counters":{"unknown":0,"failed":0,"skipped":0,"overflowed":false}}});
        assert!(check_outcome(&passed).unwrap());
        let mut failed = passed.clone();
        failed["outcome"]["counters"]["failed"] = json!(1);
        assert!(check_outcome(&failed).is_err());
        failed = passed.clone();
        failed["outcome"]["coverage"] = json!("partial");
        assert!(check_outcome(&failed).is_err());
        failed = passed;
        failed["outcome"]["counters"]
            .as_object_mut()
            .unwrap()
            .remove("overflowed");
        assert!(check_outcome(&failed).is_err());
    }
}
