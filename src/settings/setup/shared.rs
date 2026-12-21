//! Compatibility with the shared connections used by workers and activation.
//! No second copy of a grant, a PEM or a workspace key is stored.
use super::{
    manifest::Entry,
    reader::{bytes, field},
    store::{Change, Credential, Refused, Who},
    values::{Fields, Saved},
    *,
};
use crate::{
    Source,
    providers::connection as paired,
    settings::{self, Selection, Target, credentials, oauth},
    workspace,
};
use anyhow::Context as _;
use anyhow::{Result, ensure};
use serde_json::{Map, json};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

pub(super) fn regional_secret(entry: &Entry) -> Option<&str> {
    if entry.id != settings::regional_id() {
        return None;
    }
    let mut secrets = entry.fields.iter().filter(|field| field.private());
    let first = secrets.next()?;
    secrets.next().is_none().then_some(first.id.as_str())
}

pub(super) fn bundled(entry: &Entry) -> bool {
    entry.id == paired::id()
        || entry.id == settings::regional_id()
        || matches!(entry.id.as_str(), "github" | "sentry")
}

pub(super) async fn load(app: &App, entry: &Entry, connection: &str) -> Result<Saved> {
    ensure!(connection == "shared", "unsupported connection");
    let w = workspace(app).await?;
    let plugin = entry.id.as_str();
    let mut saved = Saved {
        revision: w.revision,
        schema_revision: entry.revision.clone(),
        ..Default::default()
    };
    let mut forms = credentials::forms(app).await?;
    forms.retain(|f| f["provider"] == plugin);
    saved.details.insert("forms".into(), json!(forms));
    let account = match plugin {
        "github" => w.github_owner.clone(),
        p if p == paired::id() && !w.linear_scope.is_empty() => format!(
            "{} {} · {}",
            entry.raw["display_name"].as_str().unwrap_or(p),
            w.linear_scope,
            if w.linear_oauth { "OAuth" } else { "API key" }
        ),
        p if p == settings::regional_id() => w.datadog_site.clone(),
        "sentry" if w.project_id == Source::ALL => "All accessible projects".into(),
        "sentry" if !w.project_id.is_empty() => {
            format!("{}/{} · {}", w.org, w.project, w.environment)
        }
        _ => String::new(),
    };
    saved
        .details
        .insert("connected".into(), json!(!account.is_empty()));
    if account.is_empty() {
        return Ok(saved);
    }
    saved.details.insert("account".into(), json!(account));
    let channels:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('name',c.name,'approved',g.approved,'active',c.active)
        FROM channel_settings c JOIN channel_grants g USING(team_id,generation,channel)
        WHERE c.team_id=$1 AND c.generation=$2 AND g.plugin_id=$3 AND g.connection_id='shared' AND g.operation='read' ORDER BY c.name,c.channel")
        .bind(&w.team_id).bind(w.generation).bind(plugin).fetch_all(&app.db).await?;
    saved.details.insert("channels".into(), json!(channels));
    let (raw, revision) = match settings::stored_bundle(app, plugin, None)
        .await
        .and_then(|b| {
            b.open(&app.config, plugin, "active")
                .map(|raw| (raw, b.revision))
        }) {
        Ok((v, revision)) => (Zeroizing::new(v), revision),
        Err(_) => {
            saved.details.insert(
                "problem".into(),
                json!("Saved credentials unavailable. Reconnect this account."),
            );
            return Ok(saved);
        }
    };
    let mut fields = Fields::new();
    let choice = match plugin {
        "github" if raw.starts_with("server:") || raw.starts_with("app:") => "github_app",
        "github" => {
            saved.values.insert("owner".into(), json!(w.github_owner));
            "github_oauth"
        }
        p if p == paired::id() && w.linear_oauth => {
            saved.values.insert("writes".into(), json!(w.linear_writes));
            plugin
        }
        p if p == paired::id() || p == settings::regional_id() => {
            let (key, extra) = if plugin == paired::id() {
                paired::credentials(&raw)?
            } else {
                raw.split_once(':')
                    .map_or((raw.as_str(), None), |(k, x)| (k, Some(x)))
            };
            fields.insert("api_key".into(), bytes(key));
            if let Some(extra) = extra {
                saved.private.insert(
                    if plugin == paired::id() {
                        "writeKey"
                    } else {
                        regional_secret(entry)
                            .ok_or_else(|| anyhow::anyhow!("missing regional secret"))?
                    }
                    .into(),
                    bytes(extra),
                );
            }
            if plugin == settings::regional_id() {
                saved.values.insert("site".into(), json!(w.datadog_site));
            }
            entry
                .auth
                .iter()
                .find(|c| c.kind == manifest::AuthKind::ApiKey)
                .ok_or_else(|| anyhow::anyhow!("missing API key form"))?
                .id
                .as_str()
        }
        "sentry" => {
            fields.insert("api_key".into(), bytes(&raw));
            if w.project_id == Source::ALL {
                saved.values.insert("scope".into(), json!("all"));
            } else {
                saved.values.insert("scope".into(), json!("one"));
                saved.values.insert("organization".into(), json!(w.org));
                saved.values.insert("project".into(), json!(w.project));
                saved
                    .values
                    .insert("environment".into(), json!(w.environment));
            }
            "sentry_token"
        }
        _ => anyhow::bail!("unknown plugin"),
    };
    if fields.is_empty()
        && !forms
            .iter()
            .any(|f| f["id"] == choice && f["source"] != "none")
    {
        saved.details.insert(
            "problem".into(),
            json!("App credentials are missing. Configure them to reconnect."),
        );
    }
    if raw.starts_with("oauth:") && settings::oauth::needs_reconnect(app, plugin, revision).await? {
        saved.details.insert(
            "problem".into(),
            json!("Needs reconnect. Reconnect this account in Apps."),
        );
    }
    if !fields.is_empty() {
        saved.credentials.insert(choice.into(), fields);
    }
    saved.choice = Some(choice.into());
    Ok(saved)
}

pub(super) fn inventory(
    entry: &Entry,
    operation: &str,
    result: &serde_json::Map<String, Value>,
) -> Result<Option<Value>> {
    // This built-in setup test verifies repositories within one saved installation.
    if entry.id != "github" || operation != "setup_repositories" {
        return Ok(None);
    }
    let items = result
        .get("items")
        .and_then(Value::as_array)
        .context("missing verified inventory")?;
    let repositories = items
        .iter()
        .take(30)
        .map(|item| {
            item["full_name"]
                .as_str()
                .context("missing repository name")
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(json!({
        "ok": true,
        "repositories": repositories,
        "possibly_more": result.get("cursor").is_some()
    })))
}

fn refused(e: ApiError) -> Refused {
    match e.status() {
        StatusCode::CONFLICT => Refused::Stale,
        StatusCode::FORBIDDEN => Refused::Forbidden,
        _ => Refused::Invalid,
    }
}

pub(super) async fn commit(
    app: &App,
    who: &Who<'_>,
    entry: &Entry,
    connection: &str,
    expected: i64,
    change: Change,
) -> Result<i64, Refused> {
    let session = who.session.ok_or(Refused::Forbidden)?;
    let w = workspace(app).await?;
    if connection != "shared" || w.revision != expected {
        return Err(Refused::Stale);
    }
    let plugin = entry.id.as_str();
    let Change::Save {
        choice,
        values,
        private,
        credential,
        consume,
        ..
    } = change
    else {
        let mut tx = app.db.begin().await?;
        auth::check_write(&mut tx, session).await.map_err(refused)?;
        settings::remove_connection(app, &mut tx, who.actor, expected, plugin)
            .await
            .map_err(refused)?;
        tx.commit().await?;
        return Ok(expected + 1);
    };
    let keys = match credential {
        Credential::Keep => load(app, entry, connection)
            .await?
            .credentials
            .remove(&choice.ok_or(Refused::Invalid)?)
            .ok_or(Refused::Invalid)?,
        Credential::Replace(_, fields) => fields,
        Credential::Clear(_) => return Err(Refused::Invalid),
    };
    let mut key = Zeroizing::new(
        field(&keys, "api_key")
            .map_err(|_| Refused::Invalid)?
            .to_owned(),
    );
    let value = |name: &str| {
        values
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(Refused::Invalid)
    };
    let selection = match plugin {
        p if p == paired::id() || p == settings::regional_id() => {
            if plugin == paired::id() && key.as_str() == "oauth" {
                return Err(Refused::Invalid);
            }
            let extra = if plugin == paired::id() {
                "writeKey"
            } else {
                regional_secret(entry).ok_or(Refused::Invalid)?
            };
            if private.contains_key(extra) {
                key.push(':');
                key.push_str(field(&private, extra).map_err(|_| Refused::Invalid)?);
            }
            if plugin == paired::id() {
                Selection::App(Target::Shared(paired::scope()?))
            } else {
                Selection::Regional(value("site")?)
            }
        }
        "sentry" => {
            let mut source = if value("scope")? == "all" {
                Source::all_projects()
            } else {
                Source {
                    org: value("organization")?,
                    project: value("project")?,
                    environment: value("environment")?,
                    project_id: String::new(),
                }
            };
            if source.project_id.is_empty() {
                source.project_id = settings::verify_source(app, &key, &source)
                    .await
                    .map_err(refused)?;
            }
            Selection::Source(source)
        }
        _ => return Err(Refused::Invalid),
    };
    let id = uuid::Uuid::new_v4();
    let candidate = settings::Candidate {
        session_id: session.id.clone(),
        generation: w.generation,
        selection,
        key: settings::Bundle::seal(&app.config, plugin, expected, &id.to_string(), &key)?,
        expires: std::time::Instant::now() + settings::TEST_TTL,
        supplied: true,
    };
    let _ = settings::persist_checked(app, None, Some((session, consume)), id, candidate)
        .await
        .map_err(refused)?;
    Ok(expected + 1)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Connect {
    revision: i64,
    schema_revision: String,
    auth: String,
    #[serde(default)]
    values: Map<String, Value>,
    fields: Option<BTreeMap<String, String>>,
    #[serde(default)]
    reviewed_client: bool,
    callback: Option<String>,
}

pub(super) async fn connect(
    State(app): State<App>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    query: ScopeQuery,
    body: Body<Connect>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    if scope(query)? != "shared" {
        return Err(ApiError::forbidden());
    }
    let req = parse(body)?;
    let app = active(app, "shared").await?;
    let store = store::Pg(app.clone());
    let host = host(&app, &store);
    let (entry, planner) = host.entry(&plugin)?;
    Host::current(entry, &req.schema_revision)?;
    let choice = entry
        .choice(&req.auth)
        .filter(|c| c.kind != manifest::AuthKind::ApiKey)
        .ok_or(ApiError::bad("Unknown connection method."))?;
    use super::store::Store;
    let saved = store.load(entry, "shared").await?;
    if saved.revision != req.revision {
        return Err(settings::stale());
    }
    let checked = values::validate(entry, &saved, Some(&req.auth), req.values, BTreeMap::new())
        .await
        .map_err(|_| ApiError::bad("Check the account settings."))?;
    if app.setup.registry.revisions.contains_key(&plugin) {
        if choice.kind != manifest::AuthKind::Oauth2 {
            return Err(Error::Inactive.into());
        }
        if choice.oauth.is_some()
            && req.callback
                != Some(crate::broker::oauth::redirect_uri(
                    &app.config.public_url,
                    &plugin,
                ))
        {
            return Err(settings::stale());
        }
        let view = crate::registry::load(&app, None).await?;
        let release = view
            .installed
            .get(&plugin)
            .filter(|p| Some(&p.revision) == app.setup.registry.revisions.get(&plugin))
            .ok_or_else(settings::stale)?;
        let broker = release.broker(&app, &plugin, None);
        #[cfg(test)]
        let broker = match &app.broker_endpoint {
            Some(url) => broker.with_rewrite(url),
            None => broker,
        };
        host.revalidate(entry, planner, &checked, None).await?;
        let credential = match req.fields {
            Some(_) if choice.oauth.is_some() && !req.reviewed_client => {
                return Err(ApiError::bad("Review the manual client and callback before connecting."));
            }
            None if choice.oauth.is_some() => registration::prepare(&app,&broker,&plugin,"shared").await
                .map_err(|_| ApiError::bad("Automatic registration unavailable. Check the issuer for an existing client before using manual setup."))?,
            Some(fields) => Credential::Replace(
                plugin.clone(),
                values::credential_fields(
                    choice,
                    fields
                        .into_iter()
                        .map(|(k, v)| (k, Zeroizing::new(v)))
                        .collect(),
                )
                .map_err(|_| ApiError::bad("Check the OAuth client credentials."))?,
            ),
            None => Credential::Keep,
        };

        store
            .commit(
                &who(&session),
                entry,
                "shared",
                req.revision,
                Change::Save {
                    schema_revision: req.schema_revision,
                    choice: checked.choice,
                    values: checked.values,
                    private: checked.private,
                    credential,
                    consume: None,
                },
            )
            .await
            .map_err(Error::from)?;
        let url = crate::broker::oauth::start(
            &broker,
            &plugin,
            "shared",
            &session.id,
            false,
            &app.config.public_url,
        )
        .await
        .map_err(|_| ApiError::bad("Check the OAuth client settings."))?;
        return settings::grants::login(&app, &plugin, &session.id, url).await;
    }
    let mut revision = req.revision;
    if let Some(fields) = req.fields {
        if fields.is_empty() {
            return Err(ApiError::bad("Enter all credentials."));
        }
        let _ = credentials::save(
            State(app.clone()),
            headers.clone(),
            Ok(Json(credentials::Update {
                revision,
                id: choice.id.clone(),
                fields,
            })),
        )
        .await?;
        revision += 1;
    }
    let Json(result) = match choice.id.as_str() {
        id if plugin == paired::id() && id == plugin => {
            oauth::start(
                State(app.clone()),
                headers,
                Ok(Json(oauth::Start {
                    revision,
                    writes: checked.values.get("writes") == Some(&json!(true)),
                })),
            )
            .await?
        }
        "github_app" | "github_oauth" => {
            oauth::begin_github(
                app.clone(),
                headers,
                oauth::GithubStart {
                    revision,
                    owner: checked
                        .values
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                },
                Some(choice.id == "github_app"),
            )
            .await?
        }
        _ => return Err(Error::Inactive.into()),
    };
    let url = url::Url::parse(result["url"].as_str().ok_or_else(settings::stale)?)
        .map_err(|_| settings::stale())?;
    let state = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .ok_or_else(settings::stale)?
        .1;
    Ok(Json(
        json!({"location":format!("/api/apps/setup/{plugin}/start/{state}")}),
    ))
}

pub(super) async fn start(
    State(app): State<App>,
    Path((plugin, state)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<axum::response::Redirect, ApiError> {
    let session = auth::require(&app, &headers, false).await?;
    let login:Option<String>=sqlx::query_scalar("SELECT login_url FROM plugin_oauth_state WHERE session_id=$1 AND plugin_id=$2 AND state_digest=$3 AND expires_at>now() AND login_url IS NOT NULL")
        .bind(&session.id).bind(&plugin).bind(crate::broker::state_digest(&state)).fetch_optional(&app.db).await?;
    if let Some(login) = login {
        let mut url = url::Url::parse(&login).map_err(|_| settings::stale())?;
        url.query_pairs_mut().append_pair("state", &state);
        return Ok(axum::response::Redirect::to(url.as_str()));
    }
    app.setup
        .registry
        .entry(&plugin)
        .ok_or_else(settings::stale)?;
    let url:Option<String>=sqlx::query_scalar("SELECT p->>'url' FROM (
        SELECT CASE $1::text WHEN $4 THEN linear_authorization WHEN 'github' THEN github_authorization END p,w.revision
        FROM dashboard_session s JOIN workspace w USING(team_id,generation) WHERE s.id=$2) d
        WHERE p->>'state'=$3 AND (p->>'expires')::bigint>extract(epoch from now()) AND (p->>'revision')::bigint=revision")
        .bind(plugin).bind(session.id).bind(state).bind(paired::id()).fetch_optional(&app.db).await?;
    Ok(axum::response::Redirect::to(
        &url.ok_or_else(settings::stale)?,
    ))
}
