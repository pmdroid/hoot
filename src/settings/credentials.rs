//! Only reviewed build-time metadata is trusted. Neither QuickJS nor the
//! dashboard can choose token destinations or retrieve stored credential fields.
use super::*;
use crate::config::GithubApp;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{collections::BTreeMap, sync::LazyLock};

const SHARED: &str = "shared";
type Fields = BTreeMap<String, Zeroizing<Vec<u8>>>;

#[derive(Deserialize, Serialize)]
struct Field {
    name: String,
    label: String,
    kind: String,
    max_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    accept: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Auth {
    kind: String,
    pub authorization_url: String,
    pub token_url: String,
    pub scopes: Vec<String>,
    pub write_scopes: Vec<String>,
    pub params: BTreeMap<String, String>,
    pub pkce: bool,
    pub separator: String,
}

#[derive(Deserialize)]
pub(super) struct Form {
    id: String,
    pub(super) provider: String,
    label: String,
    fields: Vec<Field>,
    auth: Auth,
}

static FORMS: LazyLock<Vec<Form>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/auth.json")))
        .expect("invalid bundled credential declarations")
});

// The one reviewed OAuth form for a provider whose destinations the
// independent approval policy pins. A plugin metadata edit must never
// redirect a client secret off-provider.
pub(super) fn oauth_form(provider: &str) -> anyhow::Result<&'static Form> {
    let approved = crate::broker::approvals()
        .get(provider)
        .context("unknown OAuth provider")?;
    let mut forms = FORMS
        .iter()
        .filter(|f| f.provider == provider && f.auth.kind == "oauth2");
    let form = forms.next().context("missing OAuth configuration")?;
    ensure!(forms.next().is_none(), "ambiguous OAuth configuration");
    let endpoints = approved
        .oauth
        .get(&form.id)
        .context("unapproved OAuth destination")?;
    ensure!(
        form.auth.authorization_url == endpoints.authorization_url
            && form.auth.token_url == endpoints.token_url,
        "unapproved OAuth destination"
    );
    Ok(form)
}

fn oauth_id(provider: &str) -> anyhow::Result<&'static str> {
    Ok(&oauth_form(provider)?.id)
}

pub(crate) fn oauth(provider: &str) -> anyhow::Result<&'static Auth> {
    Ok(&oauth_form(provider)?.auth)
}

pub(crate) fn oauth_display_name(provider: &str) -> Option<&'static str> {
    let label = oauth_form(provider).ok()?.label.as_str();
    Some(
        label
            .strip_suffix(" user OAuth")
            .or_else(|| label.strip_suffix(" OAuth"))
            .unwrap_or(label),
    )
}

fn env_client<'a>(app: &'a App, provider: &str) -> Option<&'a (String, String)> {
    match provider {
        p if p == connection::id() => app.config.linear_client.as_ref(),
        "github" => app.config.github_client.as_ref(),
        _ => None,
    }
}

fn field<'a>(fields: &'a Fields, name: &str) -> anyhow::Result<&'a str> {
    Ok(std::str::from_utf8(
        fields.get(name).context("missing credential field")?,
    )?)
}

pub(super) async fn client(
    app: &App,
    provider: &str,
) -> anyhow::Result<Option<(String, Zeroizing<String>)>> {
    let id = oauth_id(provider)?;
    if let Some(record) = vault::load(app, id, SHARED).await? {
        return Ok(Some((
            field(&record.fields, "client_id")?.into(),
            Zeroizing::new(field(&record.fields, "client_secret")?.into()),
        )));
    }
    Ok(env_client(app, provider).map(|(id, key)| (id.clone(), Zeroizing::new(key.clone()))))
}

fn app_config(fields: &Fields) -> anyhow::Result<GithubApp> {
    Ok(GithubApp {
        id: field(fields, "app_id")?.into(),
        owner: field(fields, "owner")?.into(),
        slug: field(fields, "slug")?.into(),
        pem: Zeroizing::new(field(fields, "private_key")?.into()),
    })
}

pub(super) async fn github_app(app: &App) -> anyhow::Result<Option<GithubApp>> {
    if let Some(record) = vault::load(app, "github_app", SHARED).await? {
        return Ok(Some(app_config(&record.fields)?));
    }
    Ok(app.config.github_app.as_ref().map(|cfg| GithubApp {
        id: cfg.id.clone(),
        slug: cfg.slug.clone(),
        owner: cfg.owner.clone(),
        pem: cfg.pem.clone(),
    }))
}

pub(super) async fn forms(app: &App) -> anyhow::Result<Vec<Value>> {
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT plugin_id FROM plugin_credentials WHERE team_id=$1 AND connection_id=$2",
    )
    .bind(&app.config.team_id)
    .bind(SHARED)
    .fetch_all(&app.db)
    .await?;
    let mut result = Vec::new();
    for form in FORMS.iter() {
        let env = if form.auth.kind == "githubApp" {
            app.config.github_app.is_some()
        } else {
            env_client(app, &form.provider).is_some()
        };
        let source = if stored.contains(&form.id) {
            "database"
        } else if env {
            "environment"
        } else {
            "none"
        };
        result.push(json!({
            "id": form.id, "provider": form.provider, "label": form.label,
            "fields": form.fields, "source": source,
            "callback": format!("{}/auth/{}/callback", app.config.public_url, form.provider)
        }));
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    pub(super) revision: i64,
    pub(super) id: String,
    pub(super) fields: BTreeMap<String, String>,
}

fn validate(form: &Form, raw: BTreeMap<String, String>) -> anyhow::Result<Fields> {
    let mut raw = raw
        .into_iter()
        .map(|(k, v)| (k, Zeroizing::new(v)))
        .collect::<BTreeMap<_, _>>();
    let mut fields = Fields::new();
    if raw.is_empty() {
        return Ok(fields);
    }
    ensure!(raw.len() == form.fields.len(), "wrong field count");
    for spec in &form.fields {
        let s = raw.remove(&spec.name).context("missing field")?;
        let bytes = match spec.kind.as_str() {
            "file" => Zeroizing::new(STANDARD.decode(s.as_bytes())?),
            "text" | "secret" => {
                ensure!(s.bytes().all(|b| b.is_ascii_graphic()), "invalid text");
                Zeroizing::new(s.as_bytes().to_vec())
            }
            _ => return Err(anyhow!("unknown field kind")),
        };
        ensure!(
            !bytes.is_empty() && bytes.len() <= spec.max_bytes,
            "invalid field length"
        );
        fields.insert(spec.name.clone(), bytes);
    }
    if form.auth.kind == "githubApp" {
        let cfg = app_config(&fields)?;
        ensure!(
            crate::broker::connection::valid_resource("github", &cfg.owner)
                && cfg
                    .slug
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid app identity"
        );
        let pem = cfg.pem.trim();
        ensure!(
            ["RSA PRIVATE KEY", "PRIVATE KEY"]
                .iter()
                .any(|label| pem.starts_with(&format!("-----BEGIN {label}-----"))
                    && pem.ends_with(&format!("-----END {label}-----")))
                && pem.matches("-----BEGIN").count() == 1,
            "invalid PEM"
        );
        crate::broker::connection::validate_config(&cfg.id, pem)?;
    } else {
        oauth(&form.provider)?;
    }
    Ok(fields)
}

// Use the actual persisted grant format, never the presence of another login
// option. GitHub App and GitHub OAuth configurations may coexist.
fn preserves_grant(
    app: &App,
    form: &Form,
    old: Option<&vault::Record>,
    fields: &Fields,
    grant: &str,
) -> bool {
    if form.auth.kind == "githubApp" {
        if !grant.starts_with("server:") {
            return true;
        }
        return app_config(fields)
            .is_ok_and(|cfg| grant.starts_with(&format!("server:{}:{}:", cfg.id, cfg.owner)));
    }
    if !grant.starts_with("oauth:") {
        return true;
    }
    let existing = match old {
        Some(record) => field(&record.fields, "client_id").ok(),
        None => env_client(app, &form.provider).map(|c| c.0.as_str()),
    };
    existing.is_some_and(|id| field(fields, "client_id").ok() == Some(id))
}

// For an already bound installation verify that the replacement key can
// actually see it. Never contact GitHub while holding a database lock.
async fn verify_rotation(app: &App, revision: i64, fields: &Fields) -> Result<(), ApiError> {
    let w = workspace(app).await?;
    if w.revision != revision {
        return Err(stale());
    }
    if w.github_owner.is_empty() {
        return Ok(());
    }
    let grant = stored_bundle(app, "github", None).await?;
    let binding = Zeroizing::new(grant.open(&app.config, "github", "active")?);
    if !binding.starts_with("server:") {
        return Ok(());
    }
    let cfg = app_config(fields)?;
    let prefix = format!("server:{}:{}:", cfg.id, cfg.owner);
    let installation = binding.strip_prefix(&prefix).ok_or_else(|| {
        ApiError::bad("Disconnect GitHub before changing the app or installation owner.")
    })?;
    let prepared = crate::broker::connection::prepare(
        &*app.providers,
        "github",
        &cfg.owner,
        &cfg.id,
        &cfg.pem,
    )
    .await
    .map_err(|_| ApiError::bad("The new key could not verify the connected installation."))?;
    if !prepared.starts_with(&format!("app:{}:{installation}:", cfg.id)) {
        return Err(ApiError::bad(
            "The new key belongs to another installation.",
        ));
    }
    Ok(())
}

pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Update>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let req = parse(body)?;
    let form = FORMS
        .iter()
        .find(|f| f.id == req.id)
        .ok_or_else(|| ApiError::bad("Unknown credential type."))?;
    let start = std::time::Instant::now();
    let result = store(&app, &session, form, req).await;
    crate::diag::connection("credential.save", &form.provider, start, &result);
    result
}

async fn store(app: &App, session: &auth::Session, form: &Form, req: Update) -> Response {
    let fields = validate(form, req.fields).map_err(|_| {
        ApiError::bad("Check all credential fields and the private key format and size.")
    })?;
    if form.auth.kind == "githubApp" && !fields.is_empty() {
        verify_rotation(app, req.revision, &fields).await?;
    }
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, session).await?;
    let old = vault::load_in(app, &mut tx, &form.id, SHARED).await?;
    let saved = sqlx::query_as::<_, Workspace>(
        "UPDATE workspace SET revision=revision+1
         WHERE team_id=$1 AND generation=$2 AND revision=$3 RETURNING *",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(req.revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(stale)?;
    if fields.is_empty() && old.is_none() {
        return Err(ApiError::bad("No saved configuration to remove."));
    }
    if old.as_ref().is_some_and(|v| v.revision >= saved.revision) {
        return Err(stale());
    }
    let grant = sqlx::query_as::<_, Bundle>(
        "SELECT revision,key_id,nonce,ciphertext FROM connection_credentials
         WHERE team_id=$1 AND provider=$2 FOR UPDATE",
    )
    .bind(&saved.team_id)
    .bind(&form.provider)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(grant) = grant {
        let raw = Zeroizing::new(grant.open(&app.config, &form.provider, "active")?);
        if !preserves_grant(app, form, old.as_ref(), &fields, &raw) {
            return Err(ApiError::bad(
                "Disconnect this account before deleting credentials or changing its identity.",
            ));
        }
    }
    vault::replace(app, &mut tx, &form.id, SHARED, saved.revision, &fields).await?;
    let operation = if fields.is_empty() { "remove" } else { "save" };
    audit(
        &mut tx,
        &saved.team_id,
        &session.actor,
        &format!("credentials.{operation}.{}", form.id),
    )
    .await?;
    tx.commit().await?;
    response(app, &saved).await
}
