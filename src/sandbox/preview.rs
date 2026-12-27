//! A host-local, non-renewable lease for exactly one running service.
//! Losing this table loses every URL. Only a claimed chat run can publish.
mod login;
mod proxy;
mod tailnet;
use super::{lease, seed, stats, volumes};
use crate::{App, Config, Job};
use anyhow::{Result, ensure};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hoot_sandbox_protocol::preview::{LIFETIME, LIMIT, Link};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::{Instant, timeout},
};
use uuid::Uuid;

const REFRESH: Duration = Duration::from_secs(20);
const CHECK: Duration = Duration::from_secs(5);
/// How long a preview stays up with no visit.
const IDLE: Duration = Duration::from_secs(4 * 60 * 60);

/// Where previews get their browser origins.
enum Site {
    /// One hostname per preview below a dedicated wildcard domain.
    Wildcard(String),
    /// One port per preview on the machine's Tailscale name.
    Tailnet(tailnet::Tailnet),
}

#[derive(Default)]
pub(crate) struct Manager {
    site: Option<Site>,
    grants: Mutex<HashMap<String, Arc<Grant>>>,
}

/// The ports to publish for previews on this Tailscale name, when it can serve
/// them beside this dashboard.
pub(crate) fn tailnet_ports(dashboard: &str, host: &str) -> Result<Vec<u16>> {
    Ok(tailnet::Tailnet::new(dashboard, Some(host), None)?.ports())
}

impl Manager {
    pub(crate) fn from_env(cfg: &Config) -> Result<Self> {
        if std::env::var("HOOT_PREVIEW_TLS").as_deref() == Ok("tailscale") {
            ensure!(
                std::env::var_os("HOOT_PREVIEW_DOMAIN").is_none(),
                "Unset HOOT_PREVIEW_DOMAIN when HOOT_PREVIEW_TLS=tailscale"
            );
            if !cfg.bind.ip().is_loopback() {
                tracing::warn!(
                    "Private previews disabled. Bind Hoot to loopback behind tailscale serve."
                );
                return Ok(Self::default());
            }
            let var = |name| std::env::var(name).ok();
            let (host, ports) = (var("HOOT_PREVIEW_HOST"), var("HOOT_PREVIEW_PORTS"));
            return Self::tailnet(&cfg.public_url, host.as_deref(), ports.as_deref());
        }
        let Ok(domain) = std::env::var("HOOT_PREVIEW_DOMAIN") else {
            return Ok(Self::default());
        };
        if !cfg.bind.ip().is_loopback()
            || std::env::var("HOOT_PREVIEW_TLS").as_deref() != Ok("proxy")
        {
            tracing::warn!(
                "Private previews disabled. Configure loopback behind a wildcard HTTPS proxy and HOOT_PREVIEW_TLS=proxy."
            );
            return Ok(Self::default());
        }
        Self::new(&cfg.public_url, domain)
    }
    pub(super) fn new(dashboard: &str, domain: String) -> Result<Self> {
        let url = url::Url::parse(dashboard)?;
        let host = url
            .domain()
            .ok_or_else(|| anyhow::anyhow!("dashboard domain required"))?;
        ensure!(
            domain.len() <= 220
                && domain.split('.').all(|s| !s.is_empty()
                    && s.len() <= 63
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
                && url.scheme() == "https"
                && psl::domain_str(host).is_some()
                && psl::domain_str(&domain).is_some()
                && psl::domain_str(&domain) != psl::domain_str(host)
                && url::Url::parse(&format!("https://{domain}"))?.domain() == Some(domain.as_str()),
            "Use a dedicated preview domain on a separate registrable domain"
        );
        Ok(Self {
            site: Some(Site::Wildcard(domain)),
            ..Self::default()
        })
    }
    pub(super) fn tailnet(
        dashboard: &str,
        host: Option<&str>,
        ports: Option<&str>,
    ) -> Result<Self> {
        let tailnet = tailnet::Tailnet::new(dashboard, host, ports)?;
        if tailnet.shares_dashboard {
            tracing::warn!(
                "Previews share the dashboard's hostname. A hostile preview can disturb dashboard cookies and sign you out. Use a dashboard on another domain to avoid this."
            );
        }
        Ok(Self {
            site: Some(Site::Tailnet(tailnet)),
            ..Self::default()
        })
    }
    /// End the preview this requester left in this thread, so the sandbox
    /// they are starting now can take its place. Never boot from a browser
    /// request or let another requester end it. A preview of the same run
    /// stays: its link is not even delivered yet.
    pub(super) async fn release(&self, next: &lease::Binding) -> Result<()> {
        let current = self
            .grants
            .lock()
            .unwrap()
            .values()
            .find(|g| {
                let owner = &g.job;
                owner.id != next.run_id
                    && owner.team_id == next.team_id
                    && owner.generation == next.generation
                    && owner.channel == next.channel
                    && owner.root == next.root
                    && owner.actor == next.actor
                    && owner.scope_revision == next.scope_revision
            })
            .cloned();
        if let Some(grant) = current {
            let mut closed = grant.closed.subscribe();
            grant.revoked.send_replace(true);
            let _ = timeout(Duration::from_secs(10), closed.wait_for(|done| *done)).await??;
        }
        Ok(())
    }
    /// The VMs that a published preview holds, and when each preview ends.
    pub(super) fn held(&self) -> HashMap<Uuid, stats::Preview> {
        let grants = self.grants.lock().unwrap();
        grants
            .values()
            .map(|grant| {
                let last = *grant.last.lock().unwrap();
                let preview = stats::Preview {
                    ends_at: stats::wall(grant.deadline),
                    idle_ends_at: stats::wall(last + IDLE),
                };
                (grant.vm, preview)
            })
            .collect()
    }
    pub(crate) fn configured(&self) -> bool {
        self.site.is_some()
    }
    /// Whether every Tailscale port holds a preview.
    pub(crate) fn full(&self) -> bool {
        matches!(&self.site, Some(Site::Tailnet(tailnet)) if tailnet.full())
    }
    /// What a viewer needs, for the reply that carries the link.
    pub(crate) fn access(&self) -> &'static str {
        match self.site {
            Some(Site::Tailnet(_)) => "Tailscale and Slack sign-in required",
            _ => "Slack sign-in required",
        }
    }
    fn get(&self, id: &str) -> Option<Arc<Grant>> {
        self.grants.lock().unwrap().get(id).cloned()
    }
    fn on(&self, port: u16) -> Option<Arc<Grant>> {
        let grants = self.grants.lock().unwrap();
        let mut held = grants.values();
        held.find(|g| g.slot.as_ref().is_some_and(|s| s.port == port))
            .cloned()
    }
}

pub(crate) async fn enabled(app: &App, channel: &str, revision: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM channel_settings WHERE team_id=$1 AND generation=$2
        AND channel=$3 AND sandbox AND sandbox_previews AND sandbox_revision=$4)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .bind(revision)
    .fetch_one(&app.db)
    .await
}

pub(super) struct Grant {
    id: String,
    origin: String,
    /// The exact link in the Slack reply.
    url: String,
    /// Set for a preview on a Tailscale port, which other previews reuse.
    slot: Option<tailnet::Slot>,
    vm: Uuid,
    job: Job,
    revision: i64,
    target: Option<seed::Target>,
    deadline: Instant,
    revoked: watch::Sender<bool>,
    closed: watch::Sender<bool>,
    streams: Arc<Semaphore>,
    last: Mutex<Instant>,
    link: Link,
    viewers: Mutex<login::Viewers>,
    members: tokio::sync::Mutex<HashMap<String, Instant>>,
}

impl Grant {
    pub(super) async fn prepare<S: lease::Supervisor>(
        app: &App,
        job: &Job,
        session: &mut lease::Session<S>,
        revision: i64,
        link: Link,
        lifetime: Duration,
    ) -> Result<Self> {
        let vm = session.id();
        let id = Uuid::new_v4().simple().to_string();
        let (origin, url, slot) = match &app.previews.site {
            None => anyhow::bail!("disabled"),
            Some(Site::Wildcard(domain)) => {
                let origin = format!("https://{id}.{domain}");
                (origin.clone(), format!("{origin}/"), None)
            }
            Some(Site::Tailnet(tailnet)) => {
                let slot = tailnet
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("no free preview port"))?;
                let origin = tailnet.origin(&slot);
                let url = format!("{origin}{}{id}", login::OPEN);
                (origin, url, Some(slot))
            }
        };
        let now = Instant::now();
        let (started,created):(chrono::DateTime<chrono::Utc>,Option<chrono::DateTime<chrono::Utc>>)=sqlx::query_as(
            "SELECT m.started_at,v.created_at FROM sandbox_vms m LEFT JOIN sandbox_current_volumes v ON m.volume_id=v.id
             WHERE m.vm_id=$1 AND (m.volume_id IS NULL OR v.id IS NOT NULL)").bind(vm).fetch_one(&app.db).await?;
        let left = |start: chrono::DateTime<chrono::Utc>, limit: Duration| {
            limit.saturating_sub((chrono::Utc::now() - start).to_std().unwrap_or_default())
        };
        let mut ttl = LIFETIME.min(left(started, lifetime));
        if let Some(created) = created {
            ttl = ttl.min(left(created, Duration::from_secs(86400)))
        }
        let grant = Self {
            origin,
            url,
            slot,
            id,
            vm,
            job: job.clone(),
            revision,
            target: super::policy::repository_target(&app.db, job.id).await?,
            deadline: now + ttl,
            revoked: watch::channel(false).0,
            closed: watch::channel(false).0,
            streams: Arc::new(Semaphore::new(LIMIT)),
            last: Mutex::new(now),
            link,
            viewers: Default::default(),
            members: Default::default(),
        };
        timeout(CHECK, grant.check(app, false)).await??;
        session.tunnels.shutdown().await;
        session.extend(grant.deadline);
        Ok(grant)
    }

    pub(super) fn publish<S: lease::Supervisor>(
        self,
        app: App,
        session: lease::Session<S>,
    ) -> String {
        let url = self.url.clone();
        let grant = Arc::new(self);
        app.previews
            .grants
            .lock()
            .unwrap()
            .insert(grant.id.clone(), grant.clone());
        tokio::spawn(async move {
            tokio::select! {
                _=grant.cancelled()=>{},
                _=grant.link.closed()=>{},
                _=async{
                    loop{
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        if !matches!(timeout(CHECK,grant.check(&app,false)).await,Ok(Ok(()))){break}
                    }
                }=>{}
            }
            grant.revoked.send_replace(true);
            if session.close().await {
                grant.closed.send_replace(true);
            }
            app.previews.grants.lock().unwrap().remove(&grant.id);
        });
        url
    }

    async fn cancelled(&self) {
        let mut rx = self.revoked.subscribe();
        tokio::select! {
            _=rx.wait_for(|v|*v)=>{},
            _=tokio::time::sleep_until(self.deadline)=>{}
        }
    }

    async fn member(&self, app: &App, actor: &str) -> Result<()> {
        let mut members = self.members.lock().await;
        members.retain(|_, at| at.elapsed() < REFRESH);
        if members.contains_key(actor) {
            return Ok(());
        }
        let now = Instant::now();
        let user = app.slack.member(actor).await?;
        ensure!(user.id == actor && user.eligible && user.team_id == self.job.team_id);
        ensure!(app.slack.channel(&self.job.channel, Some(actor)).await?.id == self.job.channel);
        members.insert(actor.into(), now);
        Ok(())
    }

    // The old token must still own the read, or its exact link must have
    // crossed the queue's atomic delivery boundary. No new read lease.
    async fn check(&self, app: &App, visit: bool) -> Result<()> {
        let j = &self.job;
        ensure!(
            j.team_id == app.config.team_id
                && j.generation == app.config.generation
                && !*self.revoked.borrow()
        );
        let active = self.streams.available_permits() < LIMIT;
        {
            let mut last = self.last.lock().unwrap();
            if active {
                *last = Instant::now()
            }
            ensure!(last.elapsed() < IDLE);
        }
        let (stage,saved):(String,bool)=sqlx::query_as(
            "SELECT r.stage,m.volume_id IS NOT NULL FROM queue_runs r
             JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
             JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
             JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
             JOIN sandbox_runs s ON (s.run_id,s.team_id,s.generation,s.channel,s.root,s.actor,s.scope_revision,s.sandbox_revision)=
                  (r.id,r.team_id,r.generation,r.channel,r.root,r.actor,r.scope_revision,c.sandbox_revision)
             JOIN sandbox_vms m ON (m.run_id,m.team_id,m.generation,m.channel,m.root,m.mode)=
                  (s.run_id,s.team_id,s.generation,s.channel,s.root,s.mode)
             WHERE m.vm_id=$1 AND m.token=$2 AND m.state='running' AND r.id=$3 AND r.team_id=$4 AND r.generation=$5
               AND r.channel=$6 AND r.root=$7 AND r.actor=$8 AND r.scope_revision=$9 AND c.sandbox_revision=$10
               AND w.active AND c.active AND c.sandbox AND c.sandbox_previews AND r.cutoff>t.forgotten_through
               AND NOT r.scheduled AND r.watch_parent IS NULL AND r.expires_at>clock_timestamp()
               AND s.repository_target IS NOT DISTINCT FROM $12::jsonb
               AND ((r.stage='read' AND r.token=m.token AND r.lease_until>clock_timestamp())
                    OR (r.stage IN ('send','reconcile','sent') AND strpos(r.answer,$11)>0))")
            .bind(self.vm).bind(j.token).bind(j.id).bind(&j.team_id).bind(j.generation).bind(&j.channel)
            .bind(&j.root).bind(&j.actor).bind(j.scope_revision).bind(self.revision).bind(&self.url)
            .bind(self.target.as_ref().map(sqlx::types::Json)).fetch_one(&app.db).await?;
        ensure!(!visit || stage == "sent");
        if saved {
            // The preview has its own idle limit, checked above. It counts as
            // activity, so the shorter one of saved disks does not end it.
            ensure!(volumes::current(&app.db, self.vm, true).await)
        }
        if let Some(target) = &self.target {
            crate::repositories::SeedProvider::check_preview(app, j, target).await?;
        }
        self.member(app, &j.actor).await?;
        ensure!(Instant::now() < self.deadline && !*self.revoked.borrow());
        Ok(())
    }

    async fn authorize(&self, app: &App, actor: &str) -> bool {
        if !matches!(timeout(CHECK, self.check(app, true)).await, Ok(Ok(()))) {
            self.revoked.send_replace(true);
            return false;
        }
        matches!(timeout(CHECK, self.member(app, actor)).await, Ok(Ok(())))
    }
}

fn stopped() -> Response {
    (
        StatusCode::GONE,
        "Preview stopped. Ask Hoot in the original Slack thread for a new preview.",
    )
        .into_response()
}

pub(crate) async fn route(State(app): State<App>, req: Request, next: Next) -> Response {
    let Some(site) = &app.previews.site else {
        return next.run(req).await;
    };
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let authority = req.uri().authority().map(|a| a.as_str());
    let Some(name) = host.or(authority) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if headers.get_all(header::HOST).iter().count() > 1 || authority.is_some_and(|a| a != name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if app.config.public_url.strip_prefix("https://") == Some(name) {
        // A preview is an untrusted application on another origin. Never
        // expose dashboard APIs to its browser origin, even for GETs.
        if req.uri().path().starts_with("/api/")
            && headers.contains_key(header::ORIGIN)
            && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
                != Some(&app.config.public_url)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        // A preview on another port of this hostname sends the dashboard's
        // cookies, also with requests that carry no Origin.
        if matches!(site, Site::Tailnet(_))
            && req.uri().path().starts_with("/api/")
            && headers
                .get("sec-fetch-site")
                .is_some_and(|v| v == "same-site")
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        return next.run(req).await;
    }
    if headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        != Some("https")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let grant = match site {
        Site::Wildcard(domain) => name
            .strip_suffix(domain)
            .and_then(|s| s.strip_suffix('.'))
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|id| app.previews.get(id)),
        // Only the tailnet may reach these ports, never Tailscale Funnel.
        Site::Tailnet(_) if headers.contains_key(tailnet::FUNNEL) => {
            return StatusCode::FORBIDDEN.into_response();
        }
        Site::Tailnet(tailnet) => tailnet.port(name).map(|port| app.previews.on(port)),
    };
    let Some(grant) = grant else {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    };
    let Some(grant) = grant else {
        return stopped();
    };
    let websocket = format!("wss://{name}");
    let mut response = tokio::select! {
        biased;
        _=grant.cancelled()=>stopped(),
        result=login::visit(&app,grant.clone(),req)=>result
    };
    for (key, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_static(value));
    }
    let csp = format!(
        "default-src 'self' data: blob:; script-src 'self' 'unsafe-inline' 'unsafe-eval' blob:; style-src 'self' 'unsafe-inline'; connect-src 'self' {websocket}; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; form-action 'self'; worker-src 'none'"
    );
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&csp).expect("validated preview hostname"),
    );
    response
}

#[cfg(test)]
impl Manager {
    /// As if every preview was last visited `quiet` before the idle limit.
    pub(super) fn quiet_until(&self, quiet: Duration) {
        for grant in self.grants.lock().unwrap().values() {
            *grant.last.lock().unwrap() = Instant::now() - (IDLE - quiet);
        }
    }
    pub(super) fn expire_members(&self) {
        for grant in self.grants.lock().unwrap().values() {
            grant.members.try_lock().unwrap().clear()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[test]
    fn isolated_origins_and_strict_upgrades() {
        for domain in [
            "co.uk",
            "preview.example.co.uk",
            "*.apps.example.net",
            "127.0.0.1",
            "evil.com/foo",
        ] {
            assert!(Manager::new("https://admin.example.co.uk", domain.into()).is_err())
        }
        assert!(Manager::new("https://admin.example.co.uk", "apps.example.net".into()).is_ok());
        let origin = "https://one.apps.example.net";
        for method in ["POST", "PATCH", "DELETE", "PUT"] {
            for value in [
                origin,
                "null",
                "https://two.apps.example.net",
                "https://one.apps.example.net.other.net",
            ] {
                let req = Request::builder()
                    .method(method)
                    .header("origin", value)
                    .body(Body::empty())
                    .unwrap();
                assert_eq!(proxy::allowed(&req, origin), value == origin);
            }
        }
        for key in ["service-worker", "upgrade"] {
            let req = Request::builder()
                .header(key, "websocket")
                .body(Body::empty())
                .unwrap();
            assert!(!proxy::allowed(&req, origin))
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn preview_script_cannot_fetch_dashboard_or_use_wrong_host(db: sqlx::PgPool) {
        let mut app = crate::fixtures::app(db).await;
        app.previews =
            Arc::new(Manager::new(&app.config.public_url, "demo.example.net".into()).unwrap());
        for (host, status) in [
            ("hoot.example", StatusCode::FORBIDDEN),
            ("anything.demo.example.net", StatusCode::MISDIRECTED_REQUEST),
        ] {
            let req = Request::builder()
                .uri("/api/session")
                .header("host", host)
                .header("x-forwarded-proto", "https")
                .header("origin", "https://a.demo.example.net")
                .body(Body::empty())
                .unwrap();
            let response = crate::web::router(app.clone()).oneshot(req).await.unwrap();
            assert_eq!(response.status(), status);
            assert!(
                !response
                    .headers()
                    .contains_key("access-control-allow-origin")
            );
        }
    }
}
