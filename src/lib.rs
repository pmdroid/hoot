//! Single-workspace Hoot service. The network adapters are replaceable in tests.
use std::sync::Arc;

use anyhow::{Result, ensure};
use sqlx::{PgPool, Postgres, Transaction};

mod actions;
mod agent;
mod artifacts;
pub mod auth;
pub(crate) mod broker;
mod channels;
pub mod config;
mod costs;
mod council;
mod custom_skills;
pub(crate) mod diag;
mod egress;
mod files;
mod github_webhooks;
mod images;
mod implementer;
pub use implementer::run::serve as implementer_worker;
pub mod init;
pub mod keyring;
mod limits;
mod mcp_skill_store;
mod messages;
mod notes;
mod plan;
mod plugins;
mod proposals;
mod publish;
mod repositories;
mod results;
#[doc(hidden)]
pub use plugins::plugin_worker;
pub use plugins::{Isolation, isolation as plugin_isolation};
mod recall;
mod recall_metrics;
pub mod registry;
pub mod rekey;
pub use agent::plugin::archive;
mod notification_setup;
mod oauth_flow;
pub mod paws_webhooks;
pub mod policy;
pub mod providers;
pub mod queue;
pub mod sandbox;
pub mod settings;
pub mod slack;
pub mod telemetry;
pub mod tools;
mod types;
mod visuals;
mod waiting;
pub mod web;
pub mod worker;

#[cfg(test)]
pub mod fixtures;
#[cfg(test)]
mod pilot;

pub use config::Config;
pub use policy::{AccessPolicy, Operation, TeamPolicy};
pub use types::*;
pub use web::ApiError;

pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone)]
pub struct App {
    pub(crate) registry: Arc<registry::Cache>,
    pub(crate) work_ready: Arc<queue::events::Wake>,
    pub db: PgPool,
    pub config: Arc<Config>,
    pub http: reqwest::Client,
    /// For destinations chosen by a plugin or an admin. Reaches only public addresses.
    pub(crate) egress: egress::Client,
    pub(crate) repository_cache: Arc<repositories::Cache>,
    #[cfg(test)]
    pub(crate) broker_endpoint: Option<String>,
    pub slack: Arc<dyn Slack>,
    pub providers: Arc<dyn Providers>,
    pub policy: Arc<dyn AccessPolicy>,
    pub candidates: Arc<settings::Candidates>,
    /// Reviewed Apps setup entries and the option reader.
    pub setup: Arc<settings::setup::Setup>,
    /// The reviewed tool manifest compiled into this binary.
    pub(crate) tools: Arc<agent::Catalog>,
    /// Limits sign-in requests before they reach the database.
    pub(crate) sign_in: Arc<auth::SignIn>,
    pub(crate) previews: Arc<sandbox::preview::Manager>,
    pub(crate) questions: Arc<agent::ask::Questions>,
    /// This worker's open sandboxes. Offered to runs only once a VM
    /// supervisor is installed.
    pub sandboxes: Arc<sandbox::tools::Sandboxes>,
    /// The sandbox host, when this host is ready for sandboxes. Set once at
    /// startup, after leftovers from an earlier process were reaped.
    pub sandbox: Option<Arc<sandbox::lease::Qemu>>,
    /// The VMs this process started and has not proven stopped.
    pub(crate) vms: Arc<sandbox::recycle::Vms>,
    /// This process's background Implementer runner. It claims no job and
    /// its chat tools are not offered until it is enabled.
    pub(crate) implementer: Arc<implementer::run::Host>,
}

impl App {
    pub fn new(db: PgPool, config: Config) -> Result<Self> {
        use std::time::Duration;
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(25))
            .user_agent(concat!("Hoot/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let config = Arc::new(config);
        let tools = Arc::new(agent::Catalog::bundled()?);
        tracing::info!(
            event = "startup.tools",
            revision = tools.revision(),
            "tool manifest"
        );
        Ok(Self {
            registry: Arc::default(),
            work_ready: Arc::default(),
            db,
            slack: Arc::new(slack::new(http.clone(), config.clone())),
            providers: Arc::new({
                let mut client = providers::new(http.clone());
                client.limits = config.limits;
                client
            }),
            config: config.clone(),
            http,
            egress: egress::Client::new()?,
            repository_cache: Arc::default(),
            #[cfg(test)]
            broker_endpoint: None,
            policy: Arc::new(TeamPolicy),
            candidates: Arc::default(),
            setup: Arc::new(settings::setup::Setup::bundled()?),
            tools,
            sign_in: Arc::default(),
            previews: Arc::new(sandbox::preview::Manager::from_env(&config)?),
            questions: Arc::default(),
            sandboxes: Arc::default(),
            sandbox: None,
            vms: Arc::default(),
            implementer: Arc::default(),
        })
    }
}

/// Log in the background which kernel layers isolate plugin workers on this
/// host. A host that offers fewer layers keeps running plugins and says so.
pub fn check_plugin_isolation() {
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || span.in_scope(plugins::report_isolation));
}

/// Installation changes invalidate outstanding work without reopening the owner claim.
/// A process started with stale configuration cannot roll back the generation.
pub async fn initialize(app: &App) -> Result<()> {
    let mut tx = app.db.begin().await?;
    let generation: i64 = sqlx::query_scalar(
        "INSERT INTO workspace(team_id,generation) VALUES ($1,$2)
        ON CONFLICT(team_id) DO UPDATE SET
          active=CASE WHEN workspace.generation < $2 THEN false ELSE workspace.active END,
          channel=CASE WHEN workspace.generation < $2 THEN '' ELSE workspace.channel END,
          scope_revision=workspace.scope_revision+(workspace.generation < $2)::int,
          revision=workspace.revision+(workspace.generation < $2)::int,
          generation=GREATEST(workspace.generation,$2)
        RETURNING generation",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        generation == app.config.generation,
        "installation generation is stale"
    );
    registry::seed(app, &mut tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn workspace(app: &App) -> Result<Workspace> {
    Ok(
        sqlx::query_as("SELECT * FROM workspace WHERE team_id=$1 AND generation=$2")
            .bind(&app.config.team_id)
            .bind(app.config.generation)
            .fetch_one(&app.db)
            .await?,
    )
}

pub async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    team: &str,
    actor: &str,
    action: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit_log(team_id,actor,action) VALUES ($1,$2,$3)")
        .bind(team)
        .bind(actor)
        .bind(action)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Rows removed per cleanup pass, so one pass never holds a long delete.
const AUDIT_EXPIRY_BATCH: i32 = 2000;

/// Removes one bounded batch of audit rows older than the configured period.
/// The runtime role can only append to the audit trail, so a database
/// function deletes on its behalf and keeps its own minimum age.
pub(crate) async fn expire_audit(app: &App) -> Result<()> {
    let days = app.config.audit_days;
    if days == 0 {
        return Ok(());
    }
    let count: i64 = sqlx::query_scalar("SELECT hoot_expire_audit_log($1,$2)")
        .bind(days)
        .bind(AUDIT_EXPIRY_BATCH)
        .fetch_one(&app.db)
        .await?;
    if count > 0 {
        tracing::info!(
            event = "audit.retention",
            outcome = "expired",
            count,
            "audit rows past the retention period were removed"
        );
    }
    Ok(())
}
