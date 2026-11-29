use anyhow::{ensure, Result};
use object_store::{
    aws::{AmazonS3Builder, S3ConditionalPut},
    ClientOptions, ObjectStore, RetryConfig,
};
use std::{sync::Arc, time::Duration};

pub fn store() -> Result<Arc<dyn ObjectStore>> {
    let endpoint =
        std::env::var("S3_ENDPOINT").unwrap_or_else(|_| "http://object-store:8333".into());
    ensure!(
        endpoint == "http://object-store:8333",
        "Refuse endpoint outside the owned local lab"
    );
    // Explicit credentials/endpoints, never from_env or default credential discovery.
    Ok(Arc::new(
        AmazonS3Builder::new()
            .with_endpoint(endpoint)
            .with_allow_http(true)
            .with_virtual_hosted_style_request(false)
            .with_region("local")
            .with_bucket_name("slatedb-lab")
            .with_access_key_id("slatedb-lab")
            .with_secret_access_key("local-slate-secret-only")
            .with_conditional_put(S3ConditionalPut::ETagMatch)
            .with_client_options(
                ClientOptions::new()
                    .with_allow_http(true)
                    .with_timeout(Duration::from_secs(10))
                    .with_connect_timeout(Duration::from_secs(5)),
            )
            .with_retry(RetryConfig {
                max_retries: 0,
                ..Default::default()
            })
            .build()?,
    ))
}
