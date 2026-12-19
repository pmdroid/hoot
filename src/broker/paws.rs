//! Host-only account linking for the reviewed Paws REST plugin. The archive
//! must declare these exact operations; neither planner nor model sees them.
use super::*;

pub(crate) const PLUGIN: &str = "paws";

#[derive(Clone, Copy)]
pub(crate) enum Link {
    Start,
    Exchange,
    Revoke,
}

impl Link {
    fn route(self) -> (&'static str, &'static str) {
        match self {
            Self::Start => ("link_start", "/api/integrations/hoot/v1/links/start"),
            Self::Exchange => ("link_exchange", "/api/integrations/hoot/v1/links/exchange"),
            Self::Revoke => ("link_revoke", "/api/integrations/hoot/v1/links/revoke"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct UserGrantRejected;
impl std::fmt::Display for UserGrantRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Paws rejected personal authorization")
    }
}
impl std::error::Error for UserGrantRejected {}

pub(crate) fn token(raw: &str) -> bool {
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn origin(registry: &Registry) -> Result<&str> {
    let d = registry.get(PLUGIN)?;
    let create = d
        .operations
        .get("create")
        .context("missing issue operation")?;
    ensure!(
        paws_create(PLUGIN, "create", create),
        "unsupported issue operation"
    );
    Ok(&create.origin)
}

pub(crate) fn check_link(registry: &Registry, link: Link) -> Result<()> {
    let d = registry.get(PLUGIN)?;
    let (name, route) = link.route();
    let op = d
        .operations
        .get(name)
        .context("missing account link operation")?;
    ensure!(
        op.method == "POST"
            && op.route == route
            && op.access == Access::Write
            && op.origin == origin(registry)?
            && op.mcp.is_none()
            && op.graphql.is_none(),
        "unsupported account link operation"
    );
    Ok(())
}

impl Broker {
    pub(crate) fn with_paws_grant(mut self, grant: Zeroizing<String>) -> Result<Self> {
        ensure!(token(&grant), "invalid personal authorization");
        self.paws_grant = Some(grant);
        Ok(self)
    }

    pub(crate) async fn paws_link<T: serde::de::DeserializeOwned>(
        &self,
        link: Link,
        connection_revision: i64,
        body: Option<&Value>,
        grant: Option<&str>,
    ) -> Result<T> {
        ensure!(
            matches!(link, Link::Revoke) == grant.is_some(),
            "unexpected authorization"
        );
        let (name, route) = link.route();
        let d = self.registry.get(PLUGIN)?;
        let op = d
            .operations
            .get(name)
            .context("missing account link operation")?;
        check_link(&self.registry, link)?;
        let url = Url::parse(&format!("{}{route}", op.origin))?;
        self.accept_step().await?;
        self.check_target(&url).await?;
        // Load the key and its revision together. A stale browser flow
        // must not send a replacement key to its previously pinned instance.
        let runtime = self
            .runtime
            .as_ref()
            .context("missing installed Paws app")?;
        let fields = runtime.paws_credential(connection_revision).await?;
        let headers = credential::api_headers(d, &fields)?;
        ensure!(
            headers.len() == 1
                && headers[0].0.eq_ignore_ascii_case("authorization")
                && headers[0].1.strip_prefix("Bearer ").is_some(),
            "unsupported service authorization"
        );
        let mut auth = reqwest::header::HeaderValue::from_str(&headers[0].1)?;
        auth.set_sensitive(true);
        let mut req = self
            .http
            .post(self.wire(&url))
            .header(reqwest::header::AUTHORIZATION, auth)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            req = req.json(body);
        }
        if let Some(grant) = grant {
            ensure!(token(grant), "invalid personal authorization");
            let mut header = reqwest::header::HeaderValue::from_str(grant)?;
            header.set_sensitive(true);
            req = req.header("X-Paws-User-Grant", header);
        }
        self.accept_step().await?;
        self.check_target(&url).await?;
        let output = tokio::time::timeout(Duration::from_secs(10), async {
            let mut response = req
                .send()
                .await
                .map_err(|_| anyhow!("Paws account request failed"))?;
            ensure!(
                response.status() == reqwest::StatusCode::OK,
                "Paws account request refused"
            );
            let mut bytes = Zeroizing::new(Vec::new());
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| anyhow!("Paws account response interrupted"))?
            {
                ensure!(
                    chunk.len() <= 4096 - bytes.len(),
                    "Paws account response too large"
                );
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid Paws account response"))
        })
        .await??;
        self.accept_step().await?;
        Ok(output)
    }
}
