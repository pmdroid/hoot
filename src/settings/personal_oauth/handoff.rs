//! The only staging workflow allowed to send a personal Linear credential.
//! Fixed GraphQL documents, a durable receipt, no provider retry and no Paws
//! user-token/API handoff. The worker already authorizes the tool and audience.
use super::*;
use crate::{
    Access, Grant, Job, Workspace, agent::Failure, broker::personal_oauth::GrantFence,
    providers::apps::Summary, tools::Invocation,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

const PROJECT: &str = "query HootLinearDelegationDestination($filter:ProjectFilter!,$delegate:UserFilter!){viewer{id app active guest organization{id}} projects(first:1,filter:$filter){nodes{id name}} users(first:1,filter:$delegate){nodes{id app active}}}";
const FIELDS: &str = "id identifier url title state{name} creator{id} assignee{id} delegate{id app} team{id key} project{id name}";
const ORIGIN: &str = "https://api.linear.app";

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
    call: &'a Invocation,
    grant: &'a Grant,
    target: &'a Destination,
    config: &'a PersonalOAuthConfig,
    registration: String,
    store: personal_grants::PersonalStore<'a>,
    fence: GrantFence,
    actor: Uuid,
    access_token: Zeroizing<String>,
    expires_at: i64,
    plugin_revision: i64,
    binding: crate::paws_webhooks::LinearOriginBinding,
}

impl Scope<'_> {
    async fn current(&self) -> anyhow::Result<()> {
        let live = crate::worker::plugin_scope(self.app, self.job, self.call).await?;
        ensure!(
            self.app.tools.verify_http(self.call, &live, None)? == self.grant
                && self.job.pinned_grants().contains(self.grant),
            "Linear write grant changed"
        );
        ensure!(
            self.plugin_revision == installed_revision(self.app, self.job).await?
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
                    "linear-handoff/v1",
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
                    self.grant,
                    self.plugin_revision,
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

async fn installed_revision(app: &App, job: &Job) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT i.revision FROM plugin_pins p JOIN plugin_installations i USING(team_id,plugin_id)
         WHERE p.run_id=$1 AND p.team_id=$2 AND p.plugin_id='linear'
         AND p.revision=i.revision AND i.state='enabled'",
    )
    .bind(job.id)
    .bind(&job.team_id)
    .fetch_one(&app.db)
    .await?)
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

pub(crate) fn requested(call: &Invocation) -> bool {
    call.plugin == "linear"
        && call.tool == "linear_create_issue"
        && call.operation == "Create"
        && call.writes
        && call.args["delegate_to_paws"] == true
}

pub(crate) async fn run(
    app: &App,
    job: &Job,
    live: &Workspace,
    call: &Invocation,
    grant: &Grant,
    commit: Option<(&Value, Uuid)>,
) -> Result<Summary, Failure> {
    run_inner(app, job, live, call, grant, commit)
        .await
        .map_err(|_| Failure::App("Linear handoff"))
}

async fn run_inner(
    app: &App,
    job: &Job,
    live: &Workspace,
    call: &Invocation,
    grant: &Grant,
    commit: Option<(&Value, Uuid)>,
) -> anyhow::Result<Summary> {
    ensure!(
        requested(call)
            && !job.scheduled
            && job.watch_parent.is_none()
            && grant.operation == Access::Write
            && grant.connection == "shared"
            && grant.approved,
        "invalid Linear handoff"
    );
    let config = approved(app, PROVIDER)
        .await
        .map_err(|_| anyhow!("personal Linear authorization unavailable"))?;
    let target = config
        .handoff
        .as_ref()
        .context("Linear handoff not enabled")?;
    let explicit_project = call.args["project"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok());
    ensure!(
        job.channel == target.channel_id
            && explicit_project == Some(target.project_id)
            && call
                .args
                .get("team")
                .is_none_or(|v| v == target.team_key.as_str()),
        "request is outside the staged Linear destination"
    );
    let binding = PersonalBinding {
        workspace: job.team_id.clone(),
        workspace_generation: job.generation,
        member: job.actor.clone(),
        provider: PROVIDER.into(),
        connection: grant.connection.clone(),
    };
    let registration = config.registration(&app.config.public_url)?;
    let store =
        personal_grants::PersonalStore::new(app, binding)?.for_registration(registration.clone());
    let clarification = || Summary {
        data: json!({
            "clarification":"Link or reconnect your own Linear account in Hoot before delegating. No issue was created."
        }),
        link: String::new(),
    };
    let Some((fence, raw)) = store.read().await? else {
        ensure!(commit.is_none(), "personal Linear grant missing");
        return Ok(clarification());
    };
    let token: VerifiedGrant = serde_json::from_str(&raw)?;
    ensure!(
        !token.actor_id.is_nil()
            && token.organization_id == config.organization_id
            && valid_token(&token.access_token),
        "invalid verified Linear grant"
    );
    if Utc::now().timestamp() >= token.expires_at {
        ensure!(commit.is_none(), "personal Linear grant expired");
        return Ok(clarification());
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
        grant,
        target,
        config,
        registration,
        store,
        fence,
        actor: token.actor_id,
        access_token: token.access_token,
        expires_at: token.expires_at,
        plugin_revision: installed_revision(app, job).await?,
        binding,
    };
    let project_name = scope.preflight().await?;
    let digest = scope.fingerprint(&project_name)?;
    let preview = json!({"project":target.project_id,"project_name":project_name,
        "team":target.team_key,"team_id":target.team_id,"handoff_fingerprint":digest});
    app.tools.check_workflow(call, live, &preview, false)?;
    let Some((confirmed, receipt)) = commit else {
        return Ok(Summary {
            data: preview,
            link: String::new(),
        });
    };
    ensure!(
        confirmed == &preview,
        "Linear handoff authorization changed"
    );
    authorization_receipt(app, job, call, confirmed, receipt).await?;
    scope.current().await?;
    let claim = scope
        .store
        .claim_write(scope.fence, receipt, &digest)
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
                        "title":call.args["title"],
                        "description":call.args["description"].as_str().unwrap_or_default(),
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
                _ => (id, lookup(&scope, id).await?),
            }
        }
        personal_grants::WriteClaim::LookupOnly(id) => (id, lookup(&scope, id).await?),
    };
    let summary = confirmed_issue(&issue.1, issue.0, scope.actor, target)?;
    scope.current().await?;
    crate::paws_webhooks::record_linear_origin(
        app,
        crate::paws_webhooks::LinearOrigin {
            binding: &scope.binding,
            paws_workspace: &target.paws_workspace,
            paws_project: target.paws_project,
            issue: issue.0,
            issue_identifier: summary.data["identifier"]
                .as_str()
                .context("missing confirmed issue identifier")?,
            linear_user: scope.actor,
            linear_organization: config.organization_id,
            actor: &job.actor,
            channel: &job.channel,
            thread_ts: &job.root,
            scope_revision: job.scope_revision,
            connection_id: &grant.connection,
            connection_revision: grant.revision,
            plugin_revision: scope.plugin_revision,
            grant_resource: &grant.resource,
            personal_connection_revision: scope.fence.connection_revision,
            personal_grant_generation: scope.fence.grant_generation,
        },
    )
    .await?;
    app.tools.check_workflow(call, live, &summary.data, true)?;
    Ok(summary)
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
    call: &Invocation,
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
                  AND p.proposal->'action'->'Plugin'=$5 AND p.proposal->'target'=$6)))"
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

#[cfg(test)]
pub(crate) async fn fixture(
    app: &mut App,
    binding_id: Uuid,
    paws_workspace: String,
    paws_project: Uuid,
) -> anyhow::Result<()> {
    let mut cfg = crate::fixtures::config();
    cfg.personal_oauth = Some(PersonalOAuthConfig {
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
    });
    let registration = cfg
        .personal_oauth
        .as_ref()
        .unwrap()
        .registration(&cfg.public_url)?;
    app.config = std::sync::Arc::new(cfg);
    sqlx::query("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,settings,updated_by)
        VALUES ($1,'linear','shared',17,repeat('a',64),'{}','U1') ON CONFLICT DO NOTHING")
        .bind(&app.config.team_id).execute(&app.db).await?;
    let binding = PersonalBinding {
        workspace: app.config.team_id.clone(),
        workspace_generation: app.config.generation,
        member: "U2".into(),
        provider: PROVIDER.into(),
        connection: "shared".into(),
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
        connection: "shared".into(),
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
