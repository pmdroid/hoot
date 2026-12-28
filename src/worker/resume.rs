//! Durable URL elicitation. The queue owns the original audience, lease and
//! history cutoff. Never put a ticket's opaque state into a planner or prompt.
use super::*;
use crate::{
    actions::Outcome,
    broker::{
        Planned,
        mcp::{Continuation, Login},
    },
    providers::apps::Summary,
    tools::Invocation,
};
use serde_json::Value;
use std::sync::{Mutex, atomic::Ordering};
use uuid::Uuid;
use zeroize::Zeroizing;

mod choices;
pub(super) use choices::offer_choices;
pub(crate) use choices::{ResumeState, take_selection};

pub(crate) struct Status {
    pub plugin: String,
    pub endpoint: url::Url,
    pub token: Zeroizing<String>,
    #[cfg(test)]
    pub test_url: Option<url::Url>,
}

impl Status {
    pub fn from_env() -> Result<Option<Self>> {
        let names = [
            "HOOT_MCP_STATUS_PLUGIN",
            "HOOT_MCP_STATUS_URL",
            "HOOT_MCP_STATUS_TOKEN",
        ];
        if names.iter().all(|n| std::env::var_os(n).is_none()) {
            return Ok(None);
        }
        let plugin = crate::config::required(names[0])?;
        let endpoint = url::Url::parse(&crate::config::required(names[1])?)?;
        ensure!(
            endpoint.scheme() == "https"
                && endpoint.host_str().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "invalid MCP status endpoint"
        );
        Ok(Some(Self {
            plugin,
            endpoint,
            #[cfg(test)]
            test_url: None,
            token: Zeroizing::new(crate::config::required(names[2])?),
        }))
    }

    // The endpoint and bearer credential are operator supplied. Never send a
    // gateway's OAuth token here or follow a link from a challenge.
    async fn complete(&self, app: &App, id: &str) -> Option<bool> {
        let endpoint = &self.endpoint;
        #[cfg(test)]
        let endpoint = self.test_url.as_ref().unwrap_or(endpoint);
        let mut response = app
            .http
            .get(endpoint.clone())
            .query(&[("id", id), ("include_token", "false")])
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 65536 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(serde::Deserialize)]
        struct Reply {
            status: String,
        }
        let reply: Reply = serde_json::from_slice(&bytes).ok()?;
        // Completed responses may identify the new connection instead of the request.
        match reply.status.as_str() {
            "completed" => Some(true),
            "failed" | "cancelled" | "expired" => Some(false),
            _ => None,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    call: Invocation,
    digest: String,
    input: Continuation,
    endpoint: Option<String>,
    actor: String,
    channel: String,
    root: String,
    scope: i64,
}

tokio::task_local! {
    static RETRY: Pending;
    static EVIDENCE: Mutex<Option<Summary>>;
}

pub(crate) async fn with_evidence<T>(
    summary: Summary,
    future: impl std::future::Future<Output = T>,
) -> T {
    EVIDENCE.scope(Mutex::new(Some(summary)), future).await
}

pub(crate) fn take_evidence() -> Option<Summary> {
    EVIDENCE.try_with(|m| m.lock().ok()?.take()).ok().flatten()
}

pub(super) fn attach(plan: &mut Planned, call: &Invocation, job: &Job) -> Result<()> {
    if job.mcp_ticket.is_some() {
        RETRY.try_with(|p| {
            ensure!(call == &p.call, "MCP invocation changed");
            plan.resume(&p.digest, &p.input)
        })??;
    }
    Ok(())
}

pub(super) async fn pause(
    app: &App,
    job: &Job,
    call: &Invocation,
    origin: url::Origin,
    digest: &str,
    login: &Login,
) -> Result<()> {
    ensure!(
        job.mcp_ticket.is_none() && job.watch_parent.is_none(),
        "already resumed"
    );
    let ticket = Uuid::new_v4();
    let input = login.1.as_ref().context("no MCP continuation")?;
    ensure!(
        !call.writes || input.state.is_some(),
        "write requires an MCP continuation"
    );
    let endpoint = app
        .config
        .mcp_status
        .as_ref()
        .filter(|s| input.pollable && s.plugin == call.plugin && s.endpoint.origin() == origin)
        .map(|s| s.endpoint.as_str());
    let payload = Zeroizing::new(serde_json::to_vec(&serde_json::json!({
        "call":call,"digest":digest,"input":input,"endpoint":endpoint,
        "actor":job.actor,"channel":job.channel,"root":job.root,"scope":job.scope_revision
    }))?);
    ensure!(payload.len() <= 131072, "MCP pause too large");
    let sealed = crate::visuals::seal(&app.config, job.id, &format!("mcp:{ticket}"), &payload)?;
    let updated=sqlx::query("UPDATE queue_runs r SET mcp_ticket=$3,mcp_sealed=$4,
        mcp_until=least(r.expires_at,now()+interval '15 minutes',(SELECT proposal_until FROM queue_runs WHERE id=r.edit_of))
        WHERE r.id=$1 AND token=$2 AND stage='read' AND lease_until>now() AND mcp_ticket IS NULL
        AND ((NOT $5 AND edit_of IS NULL) OR ($5 AND edit_version=1 AND EXISTS(
          SELECT FROM queue_runs p JOIN plugin_write_receipts w ON w.team_id=p.team_id AND w.receipt_id=p.id::text
          WHERE p.id=r.edit_of AND p.consumed_at IS NOT NULL AND p.proposal_until>now()
            AND w.status='failed' AND w.request_digest=$6 AND w.plugin_id=$7)))")
        .bind(job.id).bind(job.token).bind(ticket).bind(sealed).bind(call.writes).bind(digest).bind(&call.plugin).execute(&app.db).await?;
    ensure!(updated.rows_affected() == 1, "not resumable");
    let hint = if endpoint.is_some() {
        "I’ll check for completion automatically. You can also continue below."
    } else {
        "After signing in, select *I’ve signed in* to continue."
    };
    let mut last = None;
    for url in &login.0 {
        let live = super::plugin_scope(app, job, call)
            .await
            .map_err(|_| anyhow::anyhow!("revoked"))?;
        app.tools
            .verify_http(call, &live, None)
            .map_err(|_| anyhow::anyhow!("revoked"))?;
        let text = format!(
            "*{}* requests authorization for a shared connection. Only continue if you intend to share access.\n*{}*\n<{}>",
            call.plugin,
            url.origin().ascii_serialization(),
            url.as_str().replace('&', "&amp;")
        );
        if let Some(previous) = last.replace(text) {
            app.slack
                .ephemeral(&job.channel, &job.actor, Some(&job.root), &previous)
                .await?;
        }
    }
    let prompt = format!(
        "{}\n{hint} This request expires within 15 minutes or when its approval expires.",
        last.context("missing login")?
    );
    crate::waiting::announce(app, job).await?;
    if app.slack.login_prompt(job, &prompt, ticket).await.is_err() {
        sqlx::query("UPDATE queue_runs SET mcp_ticket=NULL,mcp_sealed=NULL,mcp_until=NULL,mcp_choice=NULL WHERE id=$1 AND token=$2 AND mcp_ticket=$3").bind(job.id).bind(job.token).bind(ticket).execute(&app.db).await?;
        anyhow::bail!("prompt failed")
    }
    tracing::info!(event="plugin.mcp",reason="waiting_for_login",automatic=endpoint.is_some(),run_id=%job.id,"MCP authorization pending");
    park(app, job, endpoint.is_some()).await
}

async fn park(app: &App, job: &Job, poll: bool) -> Result<()> {
    // The plan is scoped to this live lease; mark it waiting before releasing it.
    let _ = crate::plan::waiting(app, job).await;
    let res = sqlx::query(
        "UPDATE queue_runs SET ready_at=CASE WHEN mcp_choice IS NOT NULL THEN now()
        WHEN $3 THEN least(now()+interval '10 seconds',mcp_until) ELSE mcp_until END,
        token=NULL,lease_until=NULL,attempts=greatest(0,attempts-1)
        WHERE id=$1 AND token=$2 AND stage='read' AND mcp_ticket IS NOT NULL AND lease_until>now()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(poll)
    .execute(&app.db)
    .await?;
    ensure!(res.rows_affected() == 1, "lost pause lease");
    job.paused.store(true, Ordering::Release);
    super::session_status(app, job, "suspended").await;
    Ok(())
}

pub(crate) async fn click(app: &App, p: &Value) -> Result<bool> {
    let Some([action]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(false);
    };
    if choices::click(app, p, action).await? {
        return Ok(true);
    }
    let choice = match action["action_id"].as_str() {
        Some("hoot_mcp_resume") => "resume",
        Some("hoot_mcp_cancel") => "cancel",
        _ => return Ok(false),
    };
    let Some(ticket) = action["value"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
    else {
        return Ok(true);
    };
    if p["type"] != "block_actions"
        || p["team"]["id"] != app.config.team_id
        || p["api_app_id"] != app.config.app_id
        || p["container"]["type"] != "message"
        || p["container"]["is_ephemeral"] != true
        || action["type"] != "button"
        || action["block_id"] != format!("mcp:{ticket}")
    {
        return Ok(true);
    }
    let expired = sqlx::query_scalar::<_,bool>("UPDATE queue_runs r SET
        mcp_choice=CASE WHEN r.mcp_until>now() THEN $1 ELSE 'cancel' END,ready_at=now() FROM channel_workspace w
        WHERE r.mcp_ticket=$2 AND r.team_id=$3 AND r.generation=$4 AND r.actor=$5 AND r.channel=$6
        AND r.stage='read' AND r.mcp_choice IS NULL AND r.mcp_options IS NULL AND ($7::text IS NULL OR r.root=$7)
        AND w.active AND (w.team_id,w.generation,w.channel,w.scope_revision)=(r.team_id,r.generation,r.channel,r.scope_revision) RETURNING r.mcp_until<=now()")
        .bind(choice).bind(ticket).bind(&app.config.team_id).bind(app.config.generation)
        .bind(p["user"]["id"].as_str()).bind(p["container"]["channel_id"].as_str()).bind(p["container"]["thread_ts"].as_str())
        .fetch_optional(&app.db).await?;
    if let Some(expired) = expired
        && let Some(url) = p["response_url"]
            .as_str()
            .filter(|s| crate::slack::response_hook(s))
    {
        let status = if expired {
            "Expired"
        } else if choice == "cancel" {
            "Cancelled"
        } else {
            "Signed in, continuing…"
        };
        // Socket Mode must acknowledge within three seconds. The queue has
        // already accepted the decision. Never store or log the response URL.
        let slack = app.slack.clone();
        let hook = Zeroizing::new(url.to_owned());
        tokio::spawn(async move {
            if !slack.replace_login(&hook, status).await {
                tracing::warn!(
                    event = "plugin.mcp",
                    reason = "login_update_failed",
                    "Could not replace private sign-in prompt"
                );
            }
        });
    }
    Ok(true)
}

pub(super) async fn continue_run(
    app: &App,
    job: &Job,
    ticket: Uuid,
    deadline: tokio::time::Instant,
    limits: crate::limits::Limits,
) -> Result<Read> {
    let stop = |outcome| {
        if job.edit_of.is_some() {
            Read::Edit(outcome)
        } else {
            Read::Silent("mcp_stopped")
        }
    };
    let (sealed,choice,expired,options,selected) = sqlx::query_as::<_,(Option<Vec<u8>>,Option<String>,bool,Option<i16>,Option<i16>)>(
        "SELECT mcp_sealed,mcp_choice,mcp_until<=now(),mcp_options,mcp_selected FROM queue_runs WHERE id=$1 AND token=$2 AND mcp_ticket=$3")
        .bind(job.id).bind(job.token).bind(ticket).fetch_one(&app.db).await?;
    if expired || choice.is_some() {
        crate::waiting::settle(app, job, job.id, expired && choice.is_none()).await;
    }
    if options.is_some() {
        return choices::continue_choice(
            app, job, ticket, deadline, limits, sealed, expired, selected,
        )
        .await;
    }
    if expired || sealed.is_none() {
        // Slack provides no response URL for an untouched ephemeral card.
        if choice.is_none()
            && super::authorized(app, job, &[Operation::Deliver])
                .await
                .is_ok()
        {
            let _ = app.slack.ephemeral(&job.channel,&job.actor,Some(&job.root),"Sign-in request expired. The previous buttons are inactive. Ask again to continue.").await;
        }
        return Ok(stop(Outcome::Expired));
    }
    if choice.as_deref() == Some("cancel") {
        return Ok(stop(Outcome::Cancelled));
    }
    let bytes = Zeroizing::new(crate::visuals::open_unlabelled(
        &app.config,
        job.id,
        &format!("mcp:{ticket}"),
        &sealed.unwrap(),
    )?);
    let pending: Pending = serde_json::from_slice(&bytes)?;
    let call = pending.call.clone();
    ensure!(
        pending.actor == job.actor
            && pending.root == job.root
            && pending.channel == job.channel
            && pending.scope == job.scope_revision
            && call.writes == job.edit_of.is_some(),
        "MCP scope changed"
    );
    let live = super::plugin_scope(app, job, &call)
        .await
        .map_err(|_| anyhow::anyhow!("revoked"))?;
    app.tools
        .verify_http(&call, &live, None)
        .map_err(|_| anyhow::anyhow!("revoked"))?;
    if choice.is_none() {
        let Some(status) = app.config.mcp_status.as_ref().filter(|s| {
            s.plugin == call.plugin && Some(s.endpoint.as_str()) == pending.endpoint.as_deref()
        }) else {
            park(app, job, false).await?;
            return Ok(Read::Silent("mcp_waiting"));
        };
        for id in &pending.input.ids {
            match status.complete(app, id).await {
                Some(true) => (),
                Some(false) => return Ok(stop(Outcome::Cancelled)),
                None => {
                    park(app, job, true).await?;
                    return Ok(Read::Silent("mcp_waiting"));
                }
            }
        }
    }
    // Race the last poll against Cancel under the same lease. A resumed write
    // uses the ticket as a single-use receipt, including after worker failure.
    let winner = sqlx::query(
        "UPDATE queue_runs SET mcp_choice='resume'
        WHERE id=$1 AND token=$2 AND mcp_ticket=$3 AND mcp_until>clock_timestamp()
        AND lease_until>clock_timestamp() AND mcp_choice IS DISTINCT FROM 'cancel'",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(ticket)
    .execute(&app.db)
    .await?;
    if winner.rows_affected() != 1 {
        return Ok(stop(Outcome::Cancelled));
    }
    super::discovery::signed_in(app, job, &call.plugin).await?;
    let _ = crate::plan::active(app, job).await;
    super::session_status(app, job, "processing").await;
    tracing::info!(event="plugin.mcp",reason="resumed",automatic=choice.is_none(),run_id=%job.id,"MCP authorization resumed");
    if let Some(parent) = job.edit_of {
        let proposal: Option<Value> = sqlx::query_scalar(
            "SELECT proposal FROM queue_runs
            WHERE id=$1 AND consumed_at IS NOT NULL AND proposal_until>now() AND expires_at>now()
            AND stage='sent' AND actor=$2 AND channel=$3 AND root=$4 AND team_id=$5
            AND generation=$6 AND scope_revision=$7 AND grants=$8 AND proposal IS NOT NULL",
        )
        .bind(parent)
        .bind(&job.actor)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(job.scope_revision)
        .bind(&job.grants)
        .fetch_optional(&app.db)
        .await?;
        let Some(p) = proposal else {
            return Ok(stop(Outcome::Expired));
        };
        let outcome = RETRY
            .scope(
                pending,
                Box::pin(crate::actions::apply(app, job, ticket, &p, deadline)),
            )
            .await
            .unwrap_or(Outcome::Failed);
        return Ok(Read::Edit(outcome));
    }
    let Ok(summary) = RETRY
        .scope(pending, Box::pin(super::plugin(app, job, &call, None)))
        .await
    else {
        return Ok(Read::notice(
            "I couldn’t finish the authorized request. Please check the connection.".into(),
        ));
    };
    // Only the retried HTTP request carries the login ticket.
    let mut resumed = job.clone();
    resumed.mcp_ticket = None;
    let job = &resumed;
    let context = initial(app, job).await?;
    with_evidence(
        summary,
        Box::pin(investigate_with_context(
            app, job, deadline, &context, limits,
        )),
    )
    .await
}
