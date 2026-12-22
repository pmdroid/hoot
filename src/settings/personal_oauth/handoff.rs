//! The only workflow allowed to send a personal Linear credential: a
//! host-owned tool that creates one issue as the requesting member's own
//! linked Linear account and delegates it to the configured Paws agent.
//! Fixed GraphQL documents, a durable receipt, no provider retry, no shared
//! credential fallback and no Paws user-token/API handoff.
use super::*;
use crate::{Job, broker::personal_oauth::GrantFence, providers::apps::Summary, tools::Handoff};
use sha2::{Digest, Sha256};
use std::time::Duration;

const PROJECT: &str = "query HootLinearDelegationDestination($filter:ProjectFilter!,$delegate:UserFilter!){viewer{id app active guest organization{id}} projects(first:1,filter:$filter){nodes{id name}} users(first:1,filter:$delegate){nodes{id app active}}}";
const FIELDS: &str = "id identifier url title state{name} creator{id} assignee{id} delegate{id app} team{id key} project{id name}";
const ORIGIN: &str = "https://api.linear.app";
/// The model-facing host tool. Offered only in the configured channel.
pub(crate) const TOOL: &str = "linear_delegate_to_paws";
/// The channel write policy key an administrator may allow without
/// per-request confirmation.
pub(crate) const POLICY_KEY: &str = "linear/delegate_to_paws";
/// The stored origin rows keep a plugin revision column from the bundled
/// plugin era. The host-owned handoff has no plugin, so it records 0.
const NO_PLUGIN_REVISION: i64 = 0;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    channel_id: String,
    team_id: Uuid,
    team_key: String,
    project_id: Uuid,
    delegate_id: Uuid,
    notification_binding: Uuid,
    paws_workspace: String,
    paws_project: Uuid,
}

impl Destination {
    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        match std::env::var("HOOT_STAGING_LINEAR_HANDOFF") {
            Err(std::env::VarError::NotPresent) => Ok(None),
            Ok(value) => {
                let target: Self = serde_json::from_str(&value)
                    .context("invalid staged Linear handoff configuration")?;
                ensure!(target.valid(), "invalid staged Linear handoff destination");
                Ok(Some(target))
            }
            Err(_) => anyhow::bail!("invalid staged Linear handoff configuration"),
        }
    }

    /// The destination as a stable record, kept with each origin row so a
    /// changed configuration stops its Paws notices.
    fn resource(&self) -> Value {
        json!({"team":self.team_id,"project":self.project_id,"delegate":self.delegate_id})
    }

    fn valid(&self) -> bool {
        !self.channel_id.is_empty()
            && self.channel_id.len() <= 64
            && self.channel_id.starts_with(['C', 'G'])
            && self
                .channel_id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && !self.team_key.is_empty()
            && self.team_key.len() <= 32
            && self
                .team_key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && !self.paws_workspace.is_empty()
            && self.paws_workspace.len() <= 128
            && self
                .paws_workspace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && ![
                self.team_id,
                self.project_id,
                self.delegate_id,
                self.notification_binding,
                self.paws_project,
            ]
            .iter()
            .any(Uuid::is_nil)
    }
}

struct Scope<'a> {
    app: &'a App,
    job: &'a Job,
    call: &'a Handoff,
    target: &'a Destination,
    config: &'a PersonalOAuthConfig,
    registration: String,
    store: personal_grants::PersonalStore<'a>,
    fence: GrantFence,
    actor: Uuid,
    access_token: Zeroizing<String>,
    expires_at: i64,
    binding: crate::paws_webhooks::LinearOriginBinding,
}

impl Scope<'_> {
    async fn current(&self) -> anyhow::Result<()> {
        crate::worker::authorized(self.app, self.job, &[])
            .await
            .context("Linear handoff requester or channel changed")?;
        ensure!(
            self.job.channel == self.target.channel_id
                && self.fence == self.store.fence().await?
                && Utc::now().timestamp() < self.expires_at,
            "Linear personal authority changed"
        );
        ensure!(
            crate::channels::network_allowed(
                self.app,
                &self.job.team_id,
                self.job.generation,
                &self.job.channel,
                ORIGIN
            )
            .await?,
            "Linear blocked by network policy"
        );
        let binding = crate::paws_webhooks::require_origin_binding(
            self.app,
            self.target.notification_binding,
            &self.target.paws_workspace,
            self.target.paws_project,
        )
        .await?;
        ensure!(binding == self.binding, "Paws webhook binding changed");
        Ok(())
    }

    async fn query(&self, document: &str, variables: Value) -> anyhow::Result<Value> {
        self.current().await?;
        let endpoint = GRAPHQL;
        #[cfg(test)]
        let rewritten = self
            .app
            .setup
            .endpoint
            .as_ref()
            .map(|p| format!("{}/graphql", p.trim_end_matches('/')));
        #[cfg(test)]
        let endpoint = rewritten.as_deref().unwrap_or(endpoint);
        let reply: Value = response(
            self.app
                .http
                .post(endpoint)
                .timeout(Duration::from_secs(8))
                .bearer_auth(self.access_token.as_str())
                .json(&json!({"query":document,"variables":variables}))
                .send()
                .await?,
        )
        .await?;
        self.current().await?;
        ensure!(
            reply.get("errors").is_none() && reply["data"].is_object(),
            "unexpected Linear delegation response"
        );
        Ok(reply["data"].clone())
    }

    fn fingerprint(&self, project_name: &str) -> anyhow::Result<String> {
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                (
                    "linear-handoff/v2",
                    &self.registration,
                    self.binding.pin_digest()
                ),
                (
                    &self.job.team_id,
                    self.job.generation,
                    &self.job.actor,
                    &self.job.channel,
                    &self.job.root,
                    self.job.scope_revision
                ),
                (
                    self.fence.connection_revision,
                    self.fence.grant_generation,
                    self.actor
                ),
                (self.target, self.call, project_name),
            ))?)
        ))
    }

    async fn preflight(&self) -> anyhow::Result<String> {
        let out = self
            .query(
                PROJECT,
                json!({"filter":{
                    "id":{"eq":self.target.project_id},
                    "accessibleTeams":{"some":{"id":{"eq":self.target.team_id}}}
                },"delegate":{"id":{"eq":self.target.delegate_id}}}),
            )
            .await?;
        ensure!(
            viewer(json!({"data":out}), self.config.organization_id)? == self.actor,
            "personal Linear user changed"
        );
        let delegate = &out["users"]["nodes"][0];
        ensure!(
            matches_id(&delegate["id"], self.target.delegate_id)
                && delegate["app"] == true
                && delegate["active"] == true,
            "configured Paws delegate is unavailable"
        );
        let row = &out["projects"]["nodes"][0];
        ensure!(
            matches_id(&row["id"], self.target.project_id),
            "approved Linear project unavailable"
        );
        Ok(label(&row["name"])?.into())
    }
}

fn label(value: &Value) -> anyhow::Result<&str> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 512 && !v.chars().any(char::is_control))
        .context("invalid Linear label")
}
fn matches_id(value: &Value, pin: Uuid) -> bool {
    value.as_str().and_then(|raw| Uuid::parse_str(raw).ok()) == Some(pin)
}

/// The configured destination, when this run may be offered the tool:
/// an interactive run in the destination's channel.
pub(crate) fn offered(app: &App, job: &Job) -> bool {
    !job.scheduled && job.watch_parent.is_none() && configured_channel(app, &job.channel)
}

/// Whether `channel` is the configured handoff destination's channel.
pub(crate) fn configured_channel(app: &App, channel: &str) -> bool {
    app.config
        .personal_oauth
        .as_ref()
        .and_then(|config| config.handoff.as_ref())
        .is_some_and(|target| target.channel_id == channel)
}

/// What the requester is asked to confirm, or why nothing can be proposed.
pub(crate) enum Preview {
    /// The exact destination and fingerprint the write is bound to.
    Ready(Value),
    /// The requester has no current linked Linear account.
    Unlinked,
}

pub(crate) const UNLINKED: &str =
    "Link or reconnect your own Linear account in Hoot before delegating. No issue was created.";

/// Verify the requester's own grant, the configured destination and the
/// paired Paws notifications, and return the exact preview. Sends nothing.
pub(crate) async fn preview(app: &App, job: &Job, call: &Handoff) -> anyhow::Result<Preview> {
    Ok(match prepare(app, job, call, false).await? {
        Prepared::Ready(_, preview) => Preview::Ready(preview),
        Prepared::Unlinked => Preview::Unlinked,
    })
}

/// Create the issue once under the receipt, after the requester (or the
/// channel write policy) approved exactly `confirmed`.
pub(crate) async fn commit(
    app: &App,
    job: &Job,
    call: &Handoff,
    confirmed: &Value,
    receipt: Uuid,
) -> anyhow::Result<Summary> {
    let Prepared::Ready(scope, preview) = prepare(app, job, call, true).await? else {
        anyhow::bail!("personal Linear grant missing");
    };
    ensure!(
        confirmed == &preview,
        "Linear handoff authorization changed"
    );
    authorization_receipt(app, job, call, confirmed, receipt).await?;
    run(&scope, receipt, &preview).await
}

enum Prepared<'a> {
    Ready(Box<Scope<'a>>, Value),
    Unlinked,
}

async fn prepare<'a>(
    app: &'a App,
    job: &'a Job,
    call: &'a Handoff,
    committing: bool,
) -> anyhow::Result<Prepared<'a>> {
    ensure!(
        call.valid() && !job.scheduled && job.watch_parent.is_none(),
        "invalid Linear handoff"
    );
    let config = approved(app, PROVIDER)
        .await
        .map_err(|_| anyhow!("personal Linear authorization unavailable"))?;
    let target = config
        .handoff
        .as_ref()
        .context("Linear handoff not enabled")?;
    ensure!(
        job.channel == target.channel_id,
        "request is outside the configured Linear destination"
    );
    crate::worker::authorized(app, job, &[])
        .await
        .context("Linear handoff requester or channel changed")?;
    let binding = PersonalBinding {
        workspace: job.team_id.clone(),
        workspace_generation: job.generation,
        member: job.actor.clone(),
        provider: PROVIDER.into(),
        connection: CONNECTION.into(),
    };
    let registration = config.registration(&app.config.public_url)?;
    let store =
        personal_grants::PersonalStore::new(app, binding)?.for_registration(registration.clone());
    let Some((fence, raw)) = store.read().await? else {
        ensure!(!committing, "personal Linear grant missing");
        return Ok(Prepared::Unlinked);
    };
    let token: VerifiedGrant = serde_json::from_str(&raw)?;
    ensure!(
        !token.actor_id.is_nil()
            && token.organization_id == config.organization_id
            && valid_token(&token.access_token),
        "invalid verified Linear grant"
    );
    if Utc::now().timestamp() >= token.expires_at {
        ensure!(!committing, "personal Linear grant expired");
        return Ok(Prepared::Unlinked);
    }
    let binding = crate::paws_webhooks::require_origin_binding(
        app,
        target.notification_binding,
        &target.paws_workspace,
        target.paws_project,
    )
    .await?;
    let scope = Scope {
        app,
        job,
        call,
        target,
        config,
        registration,
        store,
        fence,
        actor: token.actor_id,
        access_token: token.access_token,
        expires_at: token.expires_at,
        binding,
    };
    let project_name = scope.preflight().await?;
    let digest = scope.fingerprint(&project_name)?;
    let mut summary = format!(
        "Create a Linear issue as you in {project_name} ({}) for team {} and delegate it to Paws\n{}",
        target.project_id, target.team_key, call.title
    );
    if !call.description.is_empty() {
        summary.push('\n');
        summary.push_str(&call.description);
    }
    let preview = json!({"project":target.project_id,"project_name":project_name,
        "team":target.team_key,"team_id":target.team_id,"handoff_fingerprint":digest,
        "summary":summary});
    Ok(Prepared::Ready(Box::new(scope), preview))
}

async fn run(scope: &Scope<'_>, receipt: Uuid, preview: &Value) -> anyhow::Result<Summary> {
    let (job, target, call) = (scope.job, scope.target, scope.call);
    let digest = preview["handoff_fingerprint"]
        .as_str()
        .context("missing handoff fingerprint")?;
    scope.current().await?;
    let claim = scope
        .store
        .claim_write(scope.fence, receipt, digest)
        .await?;
    let issue = match claim {
        personal_grants::WriteClaim::Submit(id) => {
            let create = format!(
                "mutation HootLinearDelegationCreate($input:IssueCreateInput!){{issueCreate(input:$input){{success issue{{{FIELDS}}}}}}}"
            );
            let sent = scope
                .query(
                    &create,
                    json!({"input":{
                        "id":id,
                        "title":call.title,
                        "description":call.description,
                        "teamId":target.team_id,"projectId":target.project_id,
                        "assigneeId":scope.actor,"delegateId":target.delegate_id
                    }}),
                )
                .await;
            match sent {
                Ok(result)
                    if result["issueCreate"]["success"] == true
                        && !result["issueCreate"]["issue"].is_null() =>
                {
                    (id, result["issueCreate"]["issue"].clone())
                }
                // Ambiguous outcome: never re-submit. Read only the durable ID.
                _ => (id, lookup(scope, id).await?),
            }
        }
        personal_grants::WriteClaim::LookupOnly(id) => (id, lookup(scope, id).await?),
    };
    let summary = confirmed_issue(&issue.1, issue.0, scope.actor, target)?;
    scope.current().await?;
    crate::paws_webhooks::record_linear_origin(
        scope.app,
        crate::paws_webhooks::LinearOrigin {
            binding: &scope.binding,
            paws_workspace: &target.paws_workspace,
            paws_project: target.paws_project,
            issue: issue.0,
            issue_identifier: summary.data["identifier"]
                .as_str()
                .context("missing confirmed issue identifier")?,
            linear_user: scope.actor,
            linear_organization: scope.config.organization_id,
            actor: &job.actor,
            channel: &job.channel,
            thread_ts: &job.root,
            scope_revision: job.scope_revision,
            connection_id: CONNECTION,
            connection_revision: scope.fence.connection_revision,
            plugin_revision: NO_PLUGIN_REVISION,
            grant_resource: &target.resource(),
            personal_connection_revision: scope.fence.connection_revision,
            personal_grant_generation: scope.fence.grant_generation,
        },
    )
    .await?;
    Ok(summary)
}

/// The destination a stored origin may still notify about: the configured
/// handoff's resource and channel, when a handoff is configured.
pub(crate) fn current_resource(app: &App) -> Option<(String, Value)> {
    let target = app.config.personal_oauth.as_ref()?.handoff.as_ref()?;
    Some((target.channel_id.clone(), target.resource()))
}

async fn lookup(scope: &Scope<'_>, id: Uuid) -> anyhow::Result<Value> {
    let doc = format!(
        "query HootLinearDelegationLookup($ids:[ID!]!){{issues(first:1,filter:{{id:{{in:$ids}}}}){{nodes{{{FIELDS}}}}}}}"
    );
    let body = scope.query(&doc, json!({"ids":[id]})).await?;
    body["issues"]["nodes"]
        .as_array()
        .and_then(|rows| rows.first().cloned())
        .context("Linear has not confirmed the issue; no second write")
}

fn confirmed_issue(
    issue: &Value,
    id: Uuid,
    human: Uuid,
    target: &Destination,
) -> anyhow::Result<Summary> {
    ensure!(
        matches_id(&issue["id"], id)
            && matches_id(&issue["creator"]["id"], human)
            && matches_id(&issue["assignee"]["id"], human)
            && matches_id(&issue["delegate"]["id"], target.delegate_id)
            && issue["delegate"]["app"] == true
            && matches_id(&issue["team"]["id"], target.team_id)
            && issue["team"]["key"] == target.team_key
            && matches_id(&issue["project"]["id"], target.project_id),
        "Linear did not confirm personal delegation"
    );
    let identifier = label(&issue["identifier"])?;
    let number = identifier
        .strip_prefix(&target.team_key)
        .and_then(|v| v.strip_prefix('-'))
        .context("invalid Linear issue key")?;
    ensure!(
        !number.starts_with('0')
            && number.bytes().all(|b| b.is_ascii_digit())
            && number.parse::<i32>().is_ok_and(|n| n > 0),
        "invalid Linear issue key"
    );
    let url = Url::parse(label(&issue["url"])?)?;
    let segments: Vec<_> = url
        .path_segments()
        .context("invalid Linear issue URL")?
        .collect();
    ensure!(
        url.origin().ascii_serialization() == "https://linear.app"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && matches!(segments.as_slice(), [workspace,"issue",key,..] if *key==identifier
                && !workspace.is_empty() && workspace.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-')),
        "invalid Linear issue URL"
    );
    let link = format!("https://linear.app/{}/issue/{}", segments[0], identifier);
    Ok(Summary {
        data: json!({"source":"linear","identifier":identifier,
        "project":label(&issue["project"]["name"])?,
        "title":label(&issue["title"])?,"state":label(&issue["state"]["name"])?}),
        link,
    })
}

async fn authorization_receipt(
    app: &App,
    job: &Job,
    call: &Handoff,
    target: &Value,
    id: Uuid,
) -> anyhow::Result<()> {
    let allowed:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM queue_runs r
         WHERE r.id=$1 AND r.token=$2 AND r.stage='read'
           AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
           AND (EXISTS(SELECT FROM channel_action_runs a
               LEFT JOIN channel_action_policy cp ON (cp.team_id,cp.generation,cp.channel)=(r.team_id,r.generation,r.channel)
               WHERE a.run_id=r.id AND a.receipt=$3 AND a.fingerprint=sha256($4)
                  AND (cp.updated_at IS NULL OR r.received_at>=cp.updated_at))
             OR EXISTS(SELECT FROM queue_runs p
               WHERE p.id=$3 AND r.edit_of=p.id AND p.consumed_at IS NOT NULL
                  AND (p.team_id,p.generation,p.channel,p.actor,p.root,p.scope_revision)
                   =(r.team_id,r.generation,r.channel,r.actor,r.root,r.scope_revision)
                  AND p.proposal->'action'->'Handoff'=$5 AND p.proposal->'target'=$6)))"
    )
    .bind(job.id).bind(job.token).bind(id)
    .bind(serde_json::to_vec(call)?).bind(serde_json::to_value(call)?).bind(target)
    .fetch_one(&app.db).await?;
    ensure!(allowed, "missing exact Linear handoff confirmation");
    Ok(())
}

/// The Linear account behind a member's current personal link.
pub(crate) struct LinkedIdentity {
    pub(crate) fence: GrantFence,
    pub(crate) user: Uuid,
    pub(crate) organization: Uuid,
}

/// Read who a member's current personal link belongs to. The sealed grant is
/// opened only for its account and organization; its tokens are dropped
/// unread and nothing is sent to the provider. `None` when personal OAuth is
/// not configured, the member has no link for the current connection
/// settings, or the link is for another organization than the configured one.
pub(crate) async fn linked_identity(
    app: &App,
    member: &str,
    connection: &str,
) -> anyhow::Result<Option<LinkedIdentity>> {
    if app.config.personal_oauth.is_none() {
        return Ok(None);
    }
    let config = approved(app, PROVIDER)
        .await
        .map_err(|_| anyhow!("personal Linear authorization unavailable"))?;
    let binding = PersonalBinding {
        workspace: app.config.team_id.clone(),
        workspace_generation: app.config.generation,
        member: member.to_owned(),
        provider: PROVIDER.into(),
        connection: connection.to_owned(),
    };
    let store = personal_grants::PersonalStore::new(app, binding)?
        .for_registration(config.registration(&app.config.public_url)?);
    let Some((fence, raw)) = store.read().await? else {
        return Ok(None);
    };
    let grant: VerifiedGrant = serde_json::from_str(&raw)?;
    Ok(
        (!grant.actor_id.is_nil() && grant.organization_id == config.organization_id).then_some(
            LinkedIdentity {
                fence,
                user: grant.actor_id,
                organization: grant.organization_id,
            },
        ),
    )
}

/// A configured personal Linear handoff for tests: channel C1, team ENG and
/// the paired Paws binding.
#[cfg(test)]
pub(crate) fn config_fixture(
    binding_id: Uuid,
    paws_workspace: String,
    paws_project: Uuid,
) -> PersonalOAuthConfig {
    PersonalOAuthConfig {
        client_id: "linear-personal-client".into(),
        organization_id: Uuid::from_u128(101),
        handoff: Some(Destination {
            channel_id: "C1".into(),
            team_id: Uuid::from_u128(102),
            team_key: "ENG".into(),
            project_id: Uuid::from_u128(103),
            delegate_id: Uuid::from_u128(104),
            notification_binding: binding_id,
            paws_workspace,
            paws_project,
        }),
    }
}

#[cfg(test)]
pub(crate) async fn fixture(
    app: &mut App,
    binding_id: Uuid,
    paws_workspace: String,
    paws_project: Uuid,
) -> anyhow::Result<()> {
    let mut cfg = crate::fixtures::config();
    cfg.personal_oauth = Some(config_fixture(binding_id, paws_workspace, paws_project));
    let registration = cfg
        .personal_oauth
        .as_ref()
        .unwrap()
        .registration(&cfg.public_url)?;
    app.config = std::sync::Arc::new(cfg);
    let binding = PersonalBinding {
        workspace: app.config.team_id.clone(),
        workspace_generation: app.config.generation,
        member: "U2".into(),
        provider: PROVIDER.into(),
        connection: CONNECTION.into(),
    };
    let store = personal_grants::PersonalStore::new(app, binding)?.for_registration(registration);
    let payload = Zeroizing::new(serde_json::to_string(&VerifiedGrant {
        access_token: Zeroizing::new("linear-personal-token-fixture".into()),
        refresh_token: Zeroizing::new("linear-refresh-token-fixture".into()),
        expires_at: Utc::now().timestamp() + 600,
        organization_id: Uuid::from_u128(101),
        actor_id: Uuid::from_u128(105),
    })?);
    store.replace(store.fence().await?, Some(&payload)).await?;
    Ok(())
}

/// Link `member` to a Linear account again, as a completed consent would, or
/// unlink them when `linear_user` is `None`. Returns the new fence.
#[cfg(test)]
pub(crate) async fn relink_fixture(
    app: &App,
    member: &str,
    linear_user: Option<Uuid>,
) -> anyhow::Result<GrantFence> {
    let config = app.config.personal_oauth.as_ref().unwrap();
    let binding = PersonalBinding {
        workspace: app.config.team_id.clone(),
        workspace_generation: app.config.generation,
        member: member.into(),
        provider: PROVIDER.into(),
        connection: CONNECTION.into(),
    };
    let store = personal_grants::PersonalStore::new(app, binding)?
        .for_registration(config.registration(&app.config.public_url)?);
    let payload = linear_user
        .map(|actor_id| {
            serde_json::to_string(&VerifiedGrant {
                access_token: Zeroizing::new("linear-personal-token-fixture".into()),
                refresh_token: Zeroizing::new("linear-refresh-token-fixture".into()),
                expires_at: Utc::now().timestamp() + 600,
                organization_id: config.organization_id,
                actor_id,
            })
            .map(Zeroizing::new)
        })
        .transpose()?;
    store
        .replace(store.fence().await?, payload.as_ref().map(|p| p.as_str()))
        .await?;
    store.fence().await
}
