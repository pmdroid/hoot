use super::*;
use reqwest::{Url, header};

const PLANNERS: &[plugins::Bundle] = include!(concat!(env!("OUT_DIR"), "/sources.rs"));
pub(super) static SOURCES: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/sources.json"))).unwrap()
});

pub(super) async fn get(
    app: &App,
    address: &str,
    origins: &[Value],
    binary: bool,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut url = Url::parse(address)?;
    for hop in 0..=1 {
        ensure!(
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && origins
                    .iter()
                    .any(|o| o == &url.origin().ascii_serialization()),
            "source destination"
        );
        #[cfg(test)]
        let target = app
            .setup
            .endpoint
            .as_ref()
            .map(|base| format!("{base}{}", url.path()))
            .unwrap_or_else(|| url.to_string());
        #[cfg(not(test))]
        let target = url.clone();
        let mut response = app
            .http
            .get(target)
            .header(
                header::ACCEPT,
                if binary {
                    "application/octet-stream"
                } else {
                    "application/json"
                },
            )
            .send()
            .await?;
        if binary && hop == 0 && response.status().is_redirection() {
            url = Url::parse(
                response
                    .headers()
                    .get(header::LOCATION)
                    .context("redirect")?
                    .to_str()?,
            )?;
            continue;
        }
        ensure!(response.status() == 200, "source unavailable");
        let mut buf = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(buf.len() + chunk.len() <= limit, "source too large");
            buf.extend_from_slice(&chunk);
        }
        return Ok(buf);
    }
    anyhow::bail!("redirect limit")
}

pub(super) async fn fetch(
    app: &App,
    source: &str,
    name: &str,
    version: &str,
) -> Result<(Vec<u8>, Value)> {
    ensure!(
        source.len() + name.len() < 128 && version.len() <= 41,
        "source limits"
    );
    if source == "npm" {
        return npm::fetch(app, name, version).await;
    }
    let planner = PLANNERS
        .iter()
        .find(|p| p.id == source)
        .context("unknown release source")?;
    let origins = SOURCES
        .iter()
        .find(|s| s["id"] == source)
        .context("source")?["origins"]
        .as_array()
        .context("origins")?;
    let mut input = json!({"name":name,"version":version});
    let plan = plugins::run(planner, input.clone()).await?;
    let metadata = get(
        app,
        plan["url"].as_str().context("metadata")?,
        origins,
        false,
        512 * 1024,
    )
    .await?;
    input["metadata"] = serde_json::from_slice(&metadata)?;
    let asset = plugins::run(planner, input).await?;
    let resolved = asset["version"].as_str().context("release")?;
    ensure!(
        npm::exact(resolved) && asset["reference"].is_string(),
        "release reference"
    );
    let bytes = get(
        app,
        asset["url"].as_str().context("asset")?,
        origins,
        true,
        archive::LIMIT,
    )
    .await?;
    ensure!(
        asset["digest"] == hash(&bytes)
            && serde_json::from_slice::<Value>(&bytes)?["manifest.json"]["version"] == resolved,
        "asset mismatch"
    );
    Ok((
        bytes,
        json!({"repository":name,"reference":asset["reference"],"version":resolved,"digest":asset["digest"],"notes":asset["notes"]}),
    ))
}
