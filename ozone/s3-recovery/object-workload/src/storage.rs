use anyhow::{Result, ensure};
use object_store::{ClientOptions, ObjectStore, RetryConfig, aws::AmazonS3Builder};
use std::{sync::Arc, time::Duration};

pub fn store() -> Result<Arc<dyn ObjectStore>> {
    let endpoint =
        std::env::var("S3_ENDPOINT").unwrap_or_else(|_| "http://object-store:8333".into());
    ensure!(
        endpoint == "http://object-store:8333",
        "Refuse endpoint outside the owned local lab"
    );
    // Explicit static lab configuration, never from_env/default provider discovery.
    Ok(Arc::new(
        AmazonS3Builder::new()
            .with_endpoint(endpoint)
            .with_allow_http(true)
            .with_virtual_hosted_style_request(false)
            .with_region("local")
            .with_bucket_name("ozone-lab")
            .with_access_key_id("hadoop")
            .with_secret_access_key("local-ozone-secret-only")
            .with_client_options(
                ClientOptions::new()
                    .with_allow_http(true)
                    .with_connect_timeout(Duration::from_secs(5))
                    .with_timeout(Duration::from_secs(10)),
            )
            .with_retry(RetryConfig {
                max_retries: 0,
                ..Default::default()
            })
            .build()?,
    ))
}
