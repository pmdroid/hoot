//! Generic Apps settings for plugin setup entries (PAS-3916). The reviewed
//! `setup.json` decides which fields, sources and tests exist; this module
//! has no provider-specific code. packages/sdk/SETTINGS_API.md is the contract.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;

use crate::{ApiError, App, auth};

mod host;
pub(crate) mod manifest;
mod mcp_skills;
pub(crate) use mcp_skills::{review_current, reviewed_reads};
mod reader;
pub(super) mod registration;
mod shared;
pub(crate) mod store;
#[cfg(test)]
mod tests;
pub(crate) mod values;

use host::{Error, Host};
pub use host::{Reads, Unavailable};

/// Largest request: a 1 MiB file as base64 plus the form.
const MAX_BODY: usize = 2 * 1024 * 1024;

/// The setup registry and the reader for option discovery and tests.
pub struct Setup {
    pub(crate) registry: Arc<manifest::Registry>,
    pub reads: Option<Arc<dyn Reads>>,
    #[cfg(test)]
    pub endpoint: Option<String>,
}

impl Setup {
    pub fn bundled() -> anyhow::Result<Self> {
        Ok(Self {
            registry: manifest::Registry::bundled()?.into(),
            reads: None,
            #[cfg(test)]
            endpoint: None,
        })
    }

    /// The SDK sample entries and planner, for host tests.
    #[cfg(test)]
    pub(crate) fn fixtures(reads: Arc<dyn Reads>) -> Self {
        Self {
            registry: manifest::Registry::load(
                include_str!(concat!(env!("OUT_DIR"), "/setup-fixtures.json")),
                &[(
                    "sample_agent",
                    include_str!(concat!(env!("OUT_DIR"), "/sample_agent.js")),
                )],
            )
            .expect("valid setup fixtures")
            .into(),
            reads: Some(reads),
            endpoint: None,
        }
    }
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/apps/setup", get(describe))
        .route("/api/apps/setup/{plugin}", get(describe_plugin))
        .route("/api/apps/setup/{plugin}/options", post(options))
        .route("/api/apps/setup/{plugin}/repositories", post(repositories))
        .route(
            "/api/apps/setup/{plugin}/mcp-skills/list",
            post(mcp_skills::list),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-skills/preview",
            post(mcp_skills::preview),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-tools/preview",
            post(mcp_skills::catalog),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-tools/approval",
            get(mcp_skills::tool_approval).post(mcp_skills::approve_tools),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-tools/revoke",
            post(mcp_skills::revoke_tools),
        )
        .route("/api/apps/setup/{plugin}/start/{state}", get(shared::start))
        .route(
            "/api/apps/setup/{plugin}/verify-issuer",
            post(verify_issuer),
        )
        .route("/api/apps/setup/{plugin}/connect", post(shared::connect))
        .route("/api/apps/setup/{plugin}/test", post(test))
        .route("/api/apps/setup/{plugin}/save", post(save))
        .route("/api/apps/setup/{plugin}/disconnect", post(disconnect))
        .route(
            "/api/apps/setup/{plugin}/mcp-skills/approved",
            get(mcp_skills::approved),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-skills/approve",
            post(mcp_skills::approve),
        )
        .route(
            "/api/apps/setup/{plugin}/mcp-skills/revoke",
            post(mcp_skills::revoke),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

type Response = Result<Json<Value>, ApiError>;
type Body<T> = Result<Json<T>, JsonRejection>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    #[serde(default = "shared")]
    connection: String,
}

fn shared() -> String {
    "shared".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnect {
    revision: i64,
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::NotFound => ApiError::new(StatusCode::NOT_FOUND, "Unknown app."),
            Error::Inactive => ApiError::new(
                StatusCode::CONFLICT,
                "This app is not active in this Hoot version.",
            ),
            Error::Bad(m) => ApiError::bad(m),
            Error::Stale => ApiError::new(
                StatusCode::CONFLICT,
                "These settings or the app changed. Refresh and try again.",
            ),
            Error::Forbidden => ApiError::forbidden(),
            Error::Limited => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many requests. Wait a minute and try again.",
            ),
            Error::Login(_) => {
                ApiError::bad("Run Test connection in Apps to complete external authorization.")
            }
            Error::Unavailable => ApiError::new(
                StatusCode::BAD_GATEWAY,
                "The service could not be reached or returned an unexpected result.",
            ),
            Error::Failed => ApiError::internal(),
        }
    }
}

// Never echo a rejected body: it may contain a secret.
fn parse<T>(body: Body<T>) -> Result<T, ApiError> {
    body.map(|Json(v)| v)
        .map_err(|_| ApiError::bad("Invalid settings request."))
}

fn scope(query: Result<Query<Scope>, impl Sized>) -> Result<String, ApiError> {
    query
        .ok()
        .map(|Query(s)| s.connection)
        .filter(|c| host::connection_ok(c))
        .ok_or_else(|| ApiError::bad("Invalid connection."))
}

fn host<'a>(app: &'a App, store: &'a store::Pg) -> Host<'a> {
    Host {
        registry: &app.setup.registry,
        store,
        reads: app.setup.reads.as_deref().unwrap_or(store),
    }
}

fn who(session: &auth::Session) -> store::Who<'_> {
    store::Who {
        session_id: &session.id,
        actor: &session.actor,
        session: Some(session),
    }
}

type ScopeQuery = Result<Query<Scope>, axum::extract::rejection::QueryRejection>;

async fn describe(State(app): State<App>, headers: HeaderMap, query: ScopeQuery) -> Response {
    auth::require(&app, &headers, false).await?;
    let connection = scope(query)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    let mut result = host(&app, &store).describe(&connection).await?;
    if connection == "shared" {
        mcp_skills::annotate(&app, &mut result).await?;
    }
    Ok(Json(result))
}

async fn describe_plugin(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
) -> Response {
    auth::require(&app, &headers, false).await?;
    let connection = scope(query)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    Ok(Json(
        host(&app, &store)
            .describe_plugin(&plugin, &connection)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowseRepositories {
    page: u32,
}

async fn repositories(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<BrowseRepositories>,
) -> Result<Json<crate::repositories::RepositoryPage>, ApiError> {
    use store::Store;
    let session = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    if request.page == 0 {
        return Err(ApiError::bad("Enter a positive repository page number."));
    }
    if !store::Pg(app.clone()).allow_read(&who(&session)).await? {
        return Err(Error::Limited.into());
    }
    let page = crate::repositories::browse(&app, &plugin, request.page).await?;
    auth::require_read(&app, &headers).await?;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyIssuer {
    schema_revision: String,
}

async fn verify_issuer(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Body<VerifyIssuer>,
) -> Response {
    use store::Store;
    let session = auth::require(&app, &headers, true).await?;
    let request = parse(body)?;
    let view = crate::registry::load(&app, None).await?;
    let entry = view.setup.entry(&plugin).ok_or(Error::NotFound)?;
    Host::current(entry, &request.schema_revision)?;
    let review = entry
        .auth
        .first()
        .and_then(|a| a.oauth.as_ref())
        .filter(|_| view.installed.contains_key(&plugin))
        .ok_or(Error::Inactive)?;
    if !store::Pg(app.clone()).allow_read(&who(&session)).await? {
        return Err(Error::Limited.into());
    }
    let endpoint = review.registration.verified_endpoint(&app.egress).await.map_err(|_| {
        ApiError::bad("Could not verify the issuer and registration endpoint. Review the plugin before registering a client.")
    })?;
    Ok(Json(serde_json::json!({"registration_endpoint":endpoint})))
}

async fn options(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
    body: Body<host::OptionsRequest>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let connection = scope(query)?;
    let req = parse(body)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    Ok(Json(
        host(&app, &store)
            .options(&who(&session), &plugin, &connection, req)
            .await?,
    ))
}

async fn test(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
    body: Body<host::TestRequest>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let connection = scope(query)?;
    let req = parse(body)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    match host(&app, &store)
        .test(&who(&session), &plugin, &connection, req)
        .await
    {
        Err(Error::Login(login)) => Ok(Json(
            serde_json::json!({"ok":false,"authorization_urls":login.0.iter().map(|u|u.as_str()).collect::<Vec<_>>()}),
        )),
        result => Ok(Json(result?)),
    }
}

async fn save(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
    body: Body<host::SaveRequest>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let connection = scope(query)?;
    let req = parse(body)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    Ok(Json(
        host(&app, &store)
            .save(&who(&session), &plugin, &connection, req)
            .await?,
    ))
}

async fn disconnect(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
    body: Body<Disconnect>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let connection = scope(query)?;
    let req = parse(body)?;
    let app = active(app, &connection).await?;
    let store = store::Pg(app.clone());
    Ok(Json(
        host(&app, &store)
            .disconnect(&who(&session), &plugin, &connection, req.revision)
            .await?,
    ))
}

struct HttpReads {
    app: App,
    connection: String,
    plugins: std::collections::BTreeMap<String, Arc<crate::registry::Portable>>,
}

#[async_trait::async_trait]
impl Reads for HttpReads {
    fn plans(&self, plugin: &str, operation: &str) -> bool {
        self.plugins.contains_key(plugin) || store::Pg(self.app.clone()).plans(plugin, operation)
    }
    fn serves(&self, plugin: &str) -> bool {
        self.plugins.contains_key(plugin) || store::Pg(self.app.clone()).serves(plugin)
    }
    async fn connected_test(&self, plugin: &str, account: &str) -> anyhow::Result<Option<Value>> {
        if self.plugins.contains_key(plugin) {
            return Ok(None);
        }
        store::Pg(self.app.clone())
            .connected_test(plugin, account)
            .await
    }
    async fn read(
        &self,
        plugin: &str,
        operation: &str,
        options: &serde_json::Map<String, Value>,
        credentials: Option<&values::Fields>,
    ) -> anyhow::Result<Value> {
        if !self.plugins.contains_key(plugin) {
            return store::Pg(self.app.clone())
                .read(plugin, operation, options, credentials)
                .await;
        }
        let p = self
            .plugins
            .get(plugin)
            .ok_or_else(|| anyhow::anyhow!("inactive"))?;
        let broker = p.broker(&self.app, plugin, None);
        #[cfg(test)]
        let broker = match &self.app.setup.endpoint {
            Some(base) => broker.with_rewrite(base),
            None => broker,
        };
        broker
            .setup_read(
                plugin,
                &self.connection,
                operation,
                Value::Object(options.clone()),
                credentials,
            )
            .await
    }
}

async fn active(mut app: App, connection: &str) -> Result<App, ApiError> {
    #[cfg(test)]
    if app.setup.reads.is_some() {
        return Ok(app);
    }
    let view = crate::registry::load(&app, None)
        .await
        .map_err(|_| ApiError::internal())?;
    app.setup = Arc::new(Setup {
        #[cfg(test)]
        endpoint: app.setup.endpoint.clone(),
        registry: view.setup.clone(),
        reads: Some(Arc::new(HttpReads {
            app: app.clone(),
            connection: connection.into(),
            plugins: view.installed.clone(),
        })),
    });
    Ok(app)
}
