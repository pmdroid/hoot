use super::*;
use crate::{ApiError, auth};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use uuid::Uuid;

type Response = Result<Json<Value>, ApiError>;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/apps/installs", get(list).post(commit))
        .route("/api/apps/review", post(review))
        .route("/api/apps/retired", post(super::retired::uninstall))
        .route(
            "/api/apps/stage",
            post(stage).layer(DefaultBodyLimit::max(3 * 1024 * 1024)),
        )
}

fn stale() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "The review expired, the installation changed or the release is incompatible. Refresh Apps and review again.",
    )
}

pub(crate) async fn installed_apps(app: &App) -> Result<Vec<Value>, sqlx::Error> {
    sqlx::query_scalar("SELECT jsonb_build_object('plugin',plugin_id,'revision',i.revision,'state',i.state,
    'update',(SELECT jsonb_build_object('failed',failures>0,'version',evidence->'version','notes',evidence->'notes','digest',encode(sha256(candidate),'hex'))
      FROM plugin_checks c WHERE c.team_id=i.team_id AND c.plugin_id=i.plugin_id AND c.publisher=v.publisher AND c.generation=$2 AND c.revision=i.revision),
    'name',convert_from(v.payload,'UTF8')::json #>> '{manifest.json,setup,plugins,0,display_name}',
    'icon',coalesce(convert_from(v.payload,'UTF8')::json #> '{manifest.json,setup,plugins,0,icon}',convert_from(v.payload,'UTF8')::json->'icon.rgba'),
    'source',publisher,'version',release,'digest',digest,'signature',v.approval #>> '{signature,key}','connection',(SELECT revision FROM plugin_settings s WHERE s.team_id=i.team_id AND s.plugin_id=i.plugin_id AND s.connection_id='shared'),
    'oauth',convert_from(v.payload,'UTF8')::jsonb #>> '{manifest.json,access,plugins,0,credential,kind}'='oauth2',
    'writes',convert_from(v.payload,'UTF8')::jsonb #> '{manifest.json,tools,providers,0,tools}' @> '[{\"access\":\"write\"}]'::jsonb,
    'write_channels',ARRAY(SELECT channel FROM channel_grants g JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
        WHERE g.team_id=i.team_id AND g.plugin_id=i.plugin_id AND g.generation=$2 AND g.approved AND c.active AND g.operation='write'),
    'channels',ARRAY(SELECT DISTINCT channel FROM channel_grants g JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
        WHERE g.team_id=i.team_id AND g.plugin_id=i.plugin_id AND g.generation=$2 AND g.approved AND c.active),
    'previous',(SELECT h.digest FROM plugin_history h WHERE h.team_id=i.team_id AND h.plugin_id=i.plugin_id AND h.digest<>i.digest AND h.reviewed ORDER BY revision DESC LIMIT 1))
    FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
    WHERE team_id=$1 AND source='archive' AND state<>'removed' ORDER BY plugin_id")
    .bind(&app.config.team_id).bind(app.config.generation).fetch_all(&app.db).await
}

async fn list(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::require_read(&app, &headers).await?;
    let team = &app.config.team_id;
    let pending:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'plugin',r.plugin_id,'source',r.source)
    FROM plugin_reviews r LEFT JOIN plugin_installations i USING(team_id,plugin_id)
    WHERE team_id=$1 AND generation=$2 AND expires_at>now() AND expected=coalesce(i.revision,0) ORDER BY expires_at DESC")
    .bind(team).bind(app.config.generation).fetch_all(&app.db).await?;
    let installed = installed_apps(&app).await?;
    let mut discovery:Vec<Value>=sqlx::query_scalar(
        "WITH cards AS (
            SELECT plugin_id,publisher,release,digest,state,payload,evidence,approval #>> '{signature,key}' AS signer FROM plugin_installations
            JOIN plugin_versions USING(team_id,plugin_id,digest) LEFT JOIN plugin_provenance USING(team_id,plugin_id,digest)
            WHERE team_id=$1
            UNION ALL SELECT DISTINCT plugin_id,source,'',digest,'pending',payload,evidence,evidence #>> '{signature,key}' FROM plugin_reviews
            WHERE team_id=$1 AND generation=$2 AND expires_at>now()
        ), manifests AS MATERIALIZED (
            SELECT plugin_id,publisher,release,digest,state,evidence,signer,convert_from(payload,'UTF8')::json->'manifest.json' AS m,convert_from(payload,'UTF8')::json->'icon.rgba' AS pixels FROM cards
        ) SELECT jsonb_build_object('plugin',plugin_id,'source',publisher,'digest',digest,'state',state,'signature',signer,
            'name',m#>>'{setup,plugins,0,display_name}','icon',coalesce(m#>'{setup,plugins,0,icon}',pixels),'runtime',m->>'runtime','evidence',evidence,
            'version',CASE WHEN release=digest THEN 'build '||left(digest,12) ELSE m->>'version' END,
            'tools',coalesce(json_array_length(m#>'{tools,providers,0,tools}'),0))
            FROM manifests ORDER BY plugin_id,release")
        .bind(team).bind(app.config.generation).fetch_all(&app.db).await?;
    // A bundle this build no longer embeds keeps its rows until an admin
    // uninstalls it; `retired` below lists it, so it gets no card here.
    discovery.retain(|card| {
        card["source"] != "embedded"
            || card["plugin"]
                .as_str()
                .is_some_and(|id| super::embedded(id).is_some())
    });
    let workers:Vec<Option<Value>>=sqlx::query_scalar("SELECT revisions FROM plugin_workers WHERE team_id=$1 AND seen>now()-interval '90 seconds'")
    .bind(team).fetch_all(&app.db).await?;
    let retired = super::retired::list(&app).await?;
    Ok(Json(
        json!({"sources":*release::SOURCES,"discovery":discovery,"pending":pending,"installed":installed,"retired":retired,"workers":workers}),
    ))
}

fn release_conflict() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "That plugin version already belongs to a different archive or publisher. Use the original archive or publish a new version.",
    )
}

fn refused(reason: &signature::Rejected) -> ApiError {
    ApiError::bad(reason.message())
}

/// A staged review keeps the signature that staging verified beside the
/// source evidence. Only the source evidence becomes provenance. An entry
/// that is not a record this host wrote invalidates the review.
fn split(mut evidence: Value) -> Option<(Value, Option<signature::Record>)> {
    let record = match evidence
        .as_object_mut()
        .and_then(|fields| fields.remove(signature::KEY))
    {
        Some(entry) => Some(signature::Record::from_value(&entry)?),
        None => None,
    };
    if evidence.as_object().is_some_and(|fields| fields.is_empty()) {
        evidence = Value::Null;
    }
    Some((evidence, record))
}

fn join(mut evidence: Value, record: Option<&signature::Record>) -> Value {
    if let Some(record) = record {
        if !evidence.is_object() {
            evidence = json!({});
        }
        evidence[signature::KEY] = record.to_value();
    }
    evidence
}

fn install_error(error: anyhow::Error) -> ApiError {
    if let Some(reason) = error.downcast_ref::<signature::Rejected>() {
        return refused(reason);
    }
    if error.downcast_ref::<DestinationConnected>().is_some() {
        return ApiError::new(
            StatusCode::CONFLICT,
            "This version changes where the app connects. Disconnect the app first, then approve the update and connect it again.",
        );
    }
    if error
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .and_then(|error| error.constraint())
        == Some("plugin_release_source_immutable")
    {
        release_conflict()
    } else {
        stale()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
enum Source {
    Local {
        bytes: String,
        /// The detached `plugin.hoot.sig` in Base64, when the admin has one.
        #[serde(default)]
        signature: Option<String>,
    },
    Npm {
        name: String,
        version: String,
    },
    Release {
        source: String,
        name: String,
        version: String,
    },
    Update {
        plugin: String,
        digest: String,
        revision: i64,
    },
    Rollback {
        plugin: String,
        digest: String,
        revision: i64,
    },
}

pub(crate) fn approval(m: &Value) -> Result<Value> {
    let access = &m["access"]["plugins"][0];
    let c = &access["credential"];
    let credential = match c["kind"].as_str() {
        Some("origin_only") => json!({"kind":"origin_only"}),
        Some("api_key") => {
            json!({"kind":"api_key","headers":c["headers"].as_array().context("headers")?.iter().map(|h|&h["name"]).collect::<Vec<_>>()})
        }
        Some("oauth2") => {
            let mut approved = json!({"kind":"oauth2","authorization_url":c["authorization_url"],"token_url":c["token_url"]});
            for key in ["public_client", "allow_write_without_scope", "resource"] {
                if let Some(value) = c.get(key) {
                    approved[key] = value.clone();
                }
            }
            if let Some(registration) = c.get("registration") {
                approved["registration_review"] = json!({"registration":registration,"scopes":c["scopes"],"write_scopes":c["write_scopes"]});
            }
            approved
        }
        Some("private_key") => {
            let exchange = &c["exchange"];
            let endpoint = exchange.as_object().map(|_| {
                format!(
                    "{}{}",
                    exchange["origin"].as_str().unwrap_or_default(),
                    exchange["route"].as_str().unwrap_or_default()
                )
            });
            json!({"kind":"private_key","exchange":endpoint})
        }
        _ => anyhow::bail!("unsupported credential"),
    };
    let ops = access["operations"].as_object().context("operations")?;
    let routes = ops
        .iter()
        .map(|(k, v)| {
            (
                k,
                format!(
                    "{} {}",
                    v["method"].as_str().unwrap_or_default(),
                    v["route"].as_str().unwrap_or_default()
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let argument_paths = ops
        .iter()
        .filter_map(|(name, v)| (v["argument_path"] == true).then_some(name))
        .collect::<Vec<_>>();
    let mcp_tools = ops
        .iter()
        .filter_map(|(k, v)| v.get("mcp_tool").map(|name| (k, name)))
        .collect::<BTreeMap<_, _>>();
    let mcp = ops
        .iter()
        .filter_map(|(k, v)| v.get("mcp").map(|version| (k, version)))
        .collect::<BTreeMap<_, _>>();
    let graphql = ops
        .iter()
        .filter_map(|(k, v)| {
            v.get("graphql")
                .filter(|value| !value.is_null())
                .map(|value| (k, value))
        })
        .collect::<BTreeMap<_, _>>();
    let text = ops
        .iter()
        .filter_map(|(k, v)| {
            v.get("text")
                .filter(|value| !value.is_null())
                .map(|value| (k, value))
        })
        .collect::<BTreeMap<_, _>>();
    let route_fields = access
        .get("routeFields")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let operations = ops
        .iter()
        .map(|(k, v)| (k, &v["access"]))
        .collect::<BTreeMap<_, _>>();
    Ok(
        json!({"version":1,"plugins":{(m["id"].as_str().context("id")?):{"origins":access["origins"],"operations":operations,"credential":credential,"mcp":mcp,"mcp_tools":mcp_tools,"graphql":graphql,"text":text,"routes":routes,"routeFields":route_fields,"argument_paths":argument_paths,"noteLinks":access.get("noteLinks").cloned().unwrap_or_else(||json!({})),"repository":access.get("repository")}}}),
    )
}

async fn stage(State(app): State<App>, headers: HeaderMap, Json(input): Json<Source>) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let team = &app.config.team_id;
    let invalid = || {
        ApiError::bad("Check the package name, version, bundle integrity and worker compatibility.")
    };
    // A rollback reactivates an archive this workspace already admitted, so
    // it shows the recorded signature instead of checking a new one.
    let mut admitted = None;
    let mut detached = None;
    let (source, payload, expected, mut evidence) = match input {
        Source::Local { bytes, signature } => {
            // A signature that cannot be decoded is a failed check, not an
            // unsigned archive.
            detached = signature.map(|text| STANDARD.decode(text).unwrap_or_default());
            (
                "Local archive".to_string(),
                STANDARD.decode(bytes).map_err(|_| invalid())?,
                None,
                Value::Null,
            )
        }
        Source::Npm { name, version } => {
            let (data, evidence) = npm::fetch(&app, &name, &version)
                .await
                .map_err(|_| invalid())?;
            (format!("npm:{name}"), data, None, evidence)
        }
        Source::Release {
            source,
            name,
            version,
        } => {
            let (data, evidence) = release::fetch(&app, &source, &name, &version)
                .await
                .map_err(|_| invalid())?;
            (format!("{source}:{name}"), data, None, evidence)
        }
        Source::Update {
            plugin,
            digest,
            revision,
        } => {
            let (source,bytes,evidence):(String,Vec<u8>,Value)=sqlx::query_as("SELECT c.publisher,candidate,c.evidence FROM plugin_checks c
                JOIN plugin_installations i USING(team_id,plugin_id,revision)
                JOIN plugin_versions v USING(team_id,plugin_id,digest,publisher)
                WHERE team_id=$1 AND plugin_id=$2 AND revision=$3 AND c.generation=$4 AND encode(sha256(candidate),'hex')=$5 AND i.state<>'removed'")
                .bind(team).bind(plugin).bind(revision).bind(app.config.generation).bind(digest).fetch_optional(&app.db).await?.ok_or_else(stale)?;
            (source, bytes, Some(revision), evidence)
        }
        Source::Rollback {
            plugin,
            digest,
            revision,
        } => {
            let v=sqlx::query_as::<_,Version>("SELECT * FROM plugin_versions WHERE team_id=$1 AND plugin_id=$2 AND digest=$3 AND reviewed AND source='archive'")
            .bind(team).bind(plugin).bind(digest).fetch_optional(&app.db).await?.ok_or_else(stale)?;
            let evidence=sqlx::query_scalar("SELECT evidence FROM plugin_provenance WHERE team_id=$1 AND plugin_id=$2 AND digest=$3").bind(team).bind(&v.plugin_id).bind(&v.digest).fetch_optional(&app.db).await?.unwrap_or(Value::Null);
            admitted = Some(v.signature());
            (v.publisher, v.payload, Some(revision), evidence)
        }
    };
    // A package source delivers the detached signature with its evidence.
    if let Some(found) = fetched_signature(&mut evidence) {
        detached = Some(found);
    }
    // Name the retired Paws release before the generic checks, which refuse
    // it too but without saying why.
    if archive::decode(&payload).is_ok()
        && serde_json::from_slice::<Value>(&payload).is_ok_and(|data| retired_paws(&data))
    {
        return Err(ApiError::bad(RETIRED_PAWS));
    }
    let v = candidate(source, payload).await.map_err(|_| invalid())?;
    let id = &v.plugin_id;
    let validated = v.validate().map_err(|_| invalid())?;
    if destination::unresolved(&validated) {
        if destination::field(&validated).is_none() {
            return Err(ApiError::bad(
                "This archive has no usable destination. Download a current build.",
            ));
        }
        if v.publisher != "Local archive" {
            return Err(ApiError::bad(
                "Install plugins with configurable destinations as a local archive.",
            ));
        }
    }
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision FROM plugin_installations WHERE team_id=$1 AND plugin_id=$2",
    )
    .bind(team)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_default();
    if expected.is_some_and(|e| e != rev) {
        return Err(stale());
    }
    // Refuse a bad or missing signature before the archive reaches review.
    let record = match admitted {
        Some(record) => record,
        None => app
            .config
            .plugin_signatures
            .admit(
                &v.publisher,
                &v.payload,
                detached.as_deref().map(signature::Proof::Detached),
                signed_before(&mut tx, team, id).await?,
            )
            .inspect_err(|reason| reason.log(id))
            .map_err(|reason| refused(&reason))?,
    };
    let evidence = join(evidence, record.as_ref());
    let attempt = Uuid::new_v4();
    sqlx::query("DELETE FROM plugin_reviews WHERE team_id=$1 AND expires_at<=now()")
        .bind(team)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO plugin_reviews(id,team_id,generation,plugin_id,expected,actor,source,payload,digest,evidence)
        SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10 WHERE (SELECT count(*) FROM plugin_reviews WHERE team_id=$2)<32 RETURNING id")
    .bind(attempt).bind(team).bind(app.config.generation).bind(id).bind(rev).bind(&session.actor).bind(&v.publisher).bind(v.payload).bind(v.digest).bind(evidence)
    .fetch_optional(&mut *tx).await?.ok_or(ApiError::bad("Too many pending reviews. Try again in an hour."))?;
    crate::audit(
        &mut tx,
        team,
        &session.actor,
        &format!("plugins.stage.{id}"),
    )
    .await?;
    tx.commit().await?;
    // The review that follows reports the signature state.
    Ok(Json(json!({"id":attempt})))
}

#[derive(sqlx::FromRow)]
struct Attempt {
    plugin_id: String,
    expected: i64,
    source: String,
    payload: Vec<u8>,
    digest: String,
    state: Option<String>,
    prior: Option<Vec<u8>>,
    previous_source: Option<String>,
    /// Source evidence only. The staged signature is in `signature`.
    evidence: Value,
    known: bool,
    #[sqlx(skip)]
    signature: Option<signature::Record>,
}
impl Attempt {
    async fn get(tx: &mut Tx<'_>, app: &App, id: Uuid) -> Result<Self, ApiError> {
        let mut attempt: Self = sqlx::query_as("SELECT r.*,i.state,v.payload prior,v.publisher previous_source,
        EXISTS(SELECT FROM plugin_versions x WHERE x.team_id=r.team_id AND x.plugin_id=r.plugin_id AND x.digest=r.digest AND x.publisher=r.source AND x.reviewed) known
        FROM plugin_reviews r LEFT JOIN plugin_installations i USING(team_id,plugin_id)
        LEFT JOIN plugin_versions v ON v.team_id=i.team_id AND v.plugin_id=i.plugin_id AND v.digest=i.digest
        WHERE r.team_id=$1 AND generation=$2 AND r.id=$3 AND r.expires_at>now() AND r.expected=coalesce(i.revision,0)")
        .bind(&app.config.team_id).bind(app.config.generation).bind(id).fetch_optional(&mut **tx).await?.ok_or_else(stale)?;
        (attempt.evidence, attempt.signature) =
            split(std::mem::take(&mut attempt.evidence)).ok_or_else(stale)?;
        Ok(attempt)
    }
    fn action(&self) -> &str {
        match (self.state.as_deref(), self.known) {
            (Some("removed"), true) => "restore",
            (_, true) => "rollback",
            (None | Some("removed"), false) => "install",
            _ => "update",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    id: Uuid,
    destination: Option<DestinationInput>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DestinationInput {
    origin: String,
    digest: String,
}

fn describe(payload: &[u8]) -> Result<Value, ApiError> {
    let data: Value = serde_json::from_slice(payload).map_err(|_| stale())?;
    let m = &data["manifest.json"];
    let setup = &m["setup"]["plugins"][0];
    // Use the exact candidate branding, not a previously installed version.
    let icon = setup
        .get("icon")
        .filter(|icon| !icon.is_null())
        .unwrap_or(&data["icon.rgba"]);
    Ok(json!({
        "name":setup["display_name"], "icon":icon, "version":m["version"],
        "access":m["access"]["plugins"][0], "tools":m["tools"]["providers"][0]["tools"],
        "skills":m["skills"]["skills"], "bodies":m["skills"]["bodies"],
        "sections":setup["sections"], "auth":setup["auth"]
    }))
}

async fn review(State(app): State<App>, headers: HeaderMap, Json(r): Json<Review>) -> Response {
    let session = auth::require(&app, &headers, r.destination.is_some()).await?;
    let mut tx = app.db.begin().await?;
    let mut id = r.id;
    let mut a = Attempt::get(&mut tx, &app, id).await?;
    if let Some(destination) = r.destination {
        auth::check_write(&mut tx, &session).await?;
        if destination.digest != a.digest || a.source != "Local archive" {
            return Err(stale());
        }
        let payload = destination::bind(&a.payload, &destination.origin).map_err(|_| {
            ApiError::bad("Enter the exact HTTPS server URL without a path, query, or credentials.")
        })?;
        let digest = hash(&payload);
        let new_id = Uuid::new_v4();
        // The signature covers the uploaded archive, whose digest is kept
        // as the template digest. It stays with the review.
        let evidence = join(json!({"templateDigest": a.digest}), a.signature.as_ref());
        let count = sqlx::query(
            "UPDATE plugin_reviews SET id=$1,payload=$2,digest=$3,evidence=$4
             WHERE id=$5 AND team_id=$6 AND generation=$7 AND digest=$8 AND expires_at>now()",
        )
        .bind(new_id)
        .bind(payload)
        .bind(&digest)
        .bind(&evidence)
        .bind(id)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&a.digest)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if count != 1 {
            return Err(stale());
        }
        crate::audit(
            &mut tx,
            &app.config.team_id,
            &session.actor,
            "plugins.stage.destination",
        )
        .await?;
        id = new_id;
        a = Attempt::get(&mut tx, &app, id).await?;
    }
    let data: Value = serde_json::from_slice(&a.payload).map_err(|_| stale())?;
    let destination_field = destination::field(&data);
    let prior: Option<Value> = a
        .prior
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()
        .map_err(|_| stale())?;
    let model = model_text::review(&data, prior.as_ref());
    let saved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2)",
    )
    .bind(&app.config.team_id)
    .bind(&a.plugin_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"saved":saved,"id":id,"destinationField":destination_field,"plugin":a.plugin_id,"revision":a.expected,"action":a.action(),"digest":a.digest,"source":a.source,"priorSource":a.previous_source,"evidence":a.evidence,
        "signature":signature::describe(a.signature.as_ref()),
        "callback":broker::oauth::redirect_uri(&app.config.public_url, &a.plugin_id),
        "candidate":describe(&a.payload)?,"prior":a.prior.as_deref().map(describe).transpose()?,"model":model}),
    ))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Decision {
    Approve {
        id: Uuid,
        digest: String,
        approve_capabilities: bool,
    },
    Disable {
        plugin: String,
        revision: i64,
    },
    Enable {
        plugin: String,
        revision: i64,
    },
    Remove {
        plugin: String,
        revision: i64,
    },
}

async fn commit(
    State(app): State<App>,
    headers: HeaderMap,
    Json(decision): Json<Decision>,
) -> Response {
    let session = auth::require(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    let mut req = Request {
        actor: session.actor,
        plugin: String::new(),
        expected: 0,
        action: String::new(),
        file: None,
        signature: None,
        publisher: None,
        target: None,
        reviewed_digest: None,
        approval: Value::Null,
    };
    let mut upload = None;
    match decision {
        Decision::Approve {
            id,
            digest,
            approve_capabilities,
        } => {
            let a = Attempt::get(&mut tx, &app, id).await?;
            if !approve_capabilities || digest != a.digest {
                return Err(stale());
            }
            let data: Value = serde_json::from_slice(&a.payload).map_err(|_| stale())?;
            let release = data["manifest.json"]["version"]
                .as_str()
                .ok_or_else(stale)?;
            // An altered template can serialize to a previously installed
            // effective digest. Check the source even on restore/rollback.
            let different: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM plugin_versions
                 WHERE team_id=$1 AND plugin_id=$2 AND release=$3
                   AND (publisher<>$4 OR release_source_digest<>
                     public.hoot_archive_source_digest($4,$5,$6)))",
            )
            .bind(&app.config.team_id)
            .bind(&a.plugin_id)
            .bind(release)
            .bind(&a.source)
            .bind(&digest)
            .bind(&a.evidence)
            .fetch_one(&mut *tx)
            .await?;
            if different {
                return Err(release_conflict());
            }
            if !a.known && !a.evidence.is_null() {
                sqlx::query("INSERT INTO plugin_provenance(team_id,plugin_id,digest,evidence) VALUES($1,$2,$3,$4)")
                  .bind(&app.config.team_id).bind(&a.plugin_id).bind(&digest).bind(&a.evidence).execute(&mut *tx).await?;
            }
            req.action = a.action().into();
            req.plugin = a.plugin_id;
            req.expected = a.expected;
            req.reviewed_digest = Some(digest.clone());
            req.publisher = Some(a.source);
            req.target = Some(digest);
            if destination::unresolved(&data) {
                return Err(ApiError::bad(
                    "Set and review the plugin destination first.",
                ));
            }
            req.approval = approval(&data["manifest.json"]).map_err(|_| stale())?;
            // The staged signature must cover this archive, or the upload it
            // was built from when the destination was set during review.
            if a.signature.as_ref().is_some_and(|record| {
                record.digest != a.digest && a.evidence["templateDigest"] != record.digest
            }) {
                return Err(stale());
            }
            upload = Some(Upload {
                payload: a.payload,
                signature: a.signature,
            });
        }
        Decision::Disable { plugin, revision } => {
            req.plugin = plugin;
            req.expected = revision;
            req.action = "disable".into()
        }
        Decision::Enable { plugin, revision } => {
            req.plugin = plugin;
            req.expected = revision;
            req.action = "enable".into()
        }
        Decision::Remove { plugin, revision } => {
            req.plugin = plugin;
            req.expected = revision;
            req.action = "remove".into()
        }
    }
    if reserved(&req.plugin) {
        return Err(stale());
    }
    let team = &app.config.team_id;
    if req.action == "enable" {
        sqlx::query("SELECT 1 FROM plugin_installations WHERE team_id=$1 AND plugin_id=$2 AND state='disabled'")
            .bind(team).bind(&req.plugin).fetch_optional(&mut *tx).await?.ok_or_else(stale)?;
    }
    sqlx::query("DELETE FROM plugin_reviews WHERE team_id=$1 AND plugin_id=$2")
        .bind(team)
        .bind(&req.plugin)
        .execute(&mut *tx)
        .await?;
    let done = change(&app, tx, req, upload).await.map_err(install_error)?;
    Ok(Json(
        json!({"revision":done.revision,"signature":signature::describe(done.signature.as_ref())}),
    ))
}

/// Take the detached signature a package source delivered with its evidence.
/// It is unverified input, so it never stays in the evidence.
pub(super) fn fetched_signature(evidence: &mut Value) -> Option<Vec<u8>> {
    let text = evidence.as_object_mut()?.remove(signature::KEY)?;
    Some(
        text.as_str()
            .and_then(|text| STANDARD.decode(text).ok())
            .unwrap_or_default(),
    )
}

pub(super) async fn candidate(source: String, payload: Vec<u8>) -> Result<Version> {
    archive::decode(&payload)?;
    let data: Value = serde_json::from_slice(&payload)?;
    let m = &data["manifest.json"];
    let id = m["id"].as_str().context("id")?;
    let auth = &m["setup"]["plugins"][0]["auth"];
    let method = if m["access"]["plugins"][0]["credential"]["kind"] == "oauth2" {
        "oauth2"
    } else {
        "apiKey"
    };
    let origin_only = m["access"]["plugins"][0]["credential"]["kind"] == "origin_only";
    let supported = if origin_only {
        auth.as_array().is_some_and(|choices| choices.is_empty())
    } else {
        auth.as_array().is_some_and(|choices| choices.len() == 1)
            && auth[0]["id"] == id
            && auth[0]["kind"] == method
    };
    if reserved(id) || !supported {
        anyhow::bail!("unsupported setup");
    }
    let v = Version {
        plugin_id: id.into(),
        digest: hash(&payload),
        payload,
        publisher: source,
        source: "archive".into(),
        reviewed: true,
        release: m["version"].as_str().unwrap().into(),
        approval: approval(m)?,
    };
    snapshot::check(&v, &data).await?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::setup::manifest::revision;

    fn bundle(source: &str) -> Value {
        let mut data: Value = serde_json::from_slice(include_bytes!("queue.hoot")).unwrap();
        let m = &mut data["manifest.json"];
        let fields =
            json!([{"name":"client_id","kind":"text","label":"Client ID","max_bytes":256}]);
        let registration = json!({
            "issuer":"https://auth.queue.example/tenant",
            "source":source,
            "registration_endpoint":"https://api.queue.example/register",
            "token_endpoint_auth_method":"none"
        });
        let access = &mut m["access"]["plugins"][0];
        access["origins"] = json!(["https://api.queue.example", "https://auth.queue.example"]);
        access["credential"] = json!({
            "kind":"oauth2","fields":fields,"public_client":true,"pkce":true,
            "authorization_url":"https://auth.queue.example/login","token_url":"https://auth.queue.example/token",
            "registration":registration,"scopes":["read"],"write_scopes":[],"separator":" "
        });
        let auth = &mut m["setup"]["plugins"][0]["auth"][0];
        auth["kind"] = json!("oauth2");
        auth["fields"] = fields;
        auth["oauth"] = json!({"registration":registration,"scopes":["read"],"write_scopes":[]});
        data
    }

    async fn admit(mut data: Value) -> Result<Version> {
        let setup = &mut data["manifest.json"]["setup"]["plugins"][0];
        setup["revision"] = json!(revision(setup)?);
        candidate("Local archive".into(), serde_json::to_vec(&data)?).await
    }

    #[test]
    fn package_review_uses_candidate_branding_and_keeps_exact_permissions() -> Result<()> {
        let mut data = bundle("explicit");
        let icon = json!({"path":"M2 2L18 18Z","color":"#6346A0"});
        data["manifest.json"]["setup"]["plugins"][0]["display_name"] = json!("Example queue");
        data["manifest.json"]["setup"]["plugins"][0]["icon"] = icon.clone();
        let review = describe(&serde_json::to_vec(&data)?)
            .expect("valid test archive must produce a review");
        assert_eq!(review["name"], "Example queue");
        assert_eq!(review["icon"], icon);
        assert_eq!(
            review["access"],
            data["manifest.json"]["access"]["plugins"][0]
        );
        assert_eq!(
            review["auth"],
            data["manifest.json"]["setup"]["plugins"][0]["auth"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn registration_requires_exact_review_and_matching_setup() -> Result<()> {
        for source in ["explicit", "metadata"] {
            let data = bundle(source);
            let approved = admit(data.clone()).await?;
            let mut changed = data.clone();
            let m = &mut changed["manifest.json"];
            let new_url = json!("https://api.queue.example/other");
            m["access"]["plugins"][0]["credential"]["registration"]["registration_endpoint"] =
                new_url.clone();
            assert!(admit(changed.clone()).await.is_err());
            changed["manifest.json"]["setup"]["plugins"][0]["auth"][0]["oauth"]["registration"]["registration_endpoint"] =
                new_url;
            let mut updated = admit(changed).await?;
            updated.approval = approved.approval;
            assert!(
                snapshot::check(&updated, &updated.validate()?)
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn registration_rejects_unsafe_declarations_even_when_setup_agrees() {
        for (key, value) in [
            ("issuer", "https://other.example"),
            ("issuer", "http://auth.queue.example"),
            ("registration_endpoint", "https://other.example/register"),
            (
                "registration_endpoint",
                "https://api.queue.example/register?x",
            ),
            ("token_endpoint_auth_method", "client_secret_basic"),
            ("source", "unknown"),
            ("client_secret", "forbidden"),
        ] {
            let mut data = bundle("explicit");
            let m = &mut data["manifest.json"];
            m["access"]["plugins"][0]["credential"]["registration"][key] = json!(value);
            m["setup"]["plugins"][0]["auth"][0]["oauth"]["registration"][key] = json!(value);
            assert!(admit(data).await.is_err(), "{key}");
        }
        for key in ["pkce", "public_client"] {
            let mut data = bundle("metadata");
            data["manifest.json"]["access"]["plugins"][0]["credential"][key] = json!(false);
            assert!(admit(data).await.is_err());
        }
        let mut data = bundle("explicit");
        data["manifest.json"]["setup"]["plugins"][0]["auth"][0]["oauth"]["scopes"] = json!([]);
        assert!(admit(data).await.is_err());
    }
}
