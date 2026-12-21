use std::env;
use std::time::Duration;

use anyhow::{Context, Result};

fn first_non_empty_env(keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| env::var(k).ok())
        .map(|v| v.trim().to_owned())
        .find(|v| !v.is_empty())
}

pub fn proxy_from_env() -> Option<String> {
    first_non_empty_env(&["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"])
}

pub fn build_http_client() -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("skyiphone/", env!("CARGO_PKG_VERSION")));

    if let Some(proxy) = proxy_from_env() {
        let p = reqwest::Proxy::all(&proxy)
            .with_context(|| format!("invalid proxy URL in HTTPS_PROXY/HTTP_PROXY: {proxy}"))?
            .no_proxy(reqwest::NoProxy::from_env());
        builder = builder.proxy(p);
    }

    builder.build().context("failed to build HTTP client")
}
