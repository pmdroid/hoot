//! Admin-only provisioning of a generic Paws webhook. No planner,
//! channel tool, or regular Paws integration credential participates.
use super::{LIMIT, Settings, handoff_origin, opaque, receive_for};
use crate::{ApiError, App, auth, notification_setup::Target, visuals};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;
use zeroize::Zeroizing;

const CALLBACK: &str = "/api/integrations/paws/v1/webhooks";
const REDEEM: &str = "/api/webhook-setup/v1/redeem";
const FIELDS: &str =
    "b.id,b.origin,b.callback,b.plugin_revision,b.setup_digest,b.key_id,b.sealed_signer,
                      b.subscription,b.workspace_id,b.project_id,b.subscription_revision";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Subscription {
    id: String,
    url: String,
    #[serde(deserialize_with = "explicit_project_scope")]
    project_id: Option<String>,
    events: Vec<String>,
    enabled: bool,
    verified: bool,
    revision: i64,
}

// The verified provider must positively declare null for all projects;
// an older or incomplete response cannot silently grant workspace scope.
fn explicit_project_scope<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Redeemed {
    workspace_id: String,
    subscription: Subscription,
}

impl Redeemed {
    fn valid(&self, callback: &str, workspace: &str) -> bool {
        let sub = &self.subscription;
        self.workspace_id == workspace
            && opaque(&sub.id)
            && sub
                .project_id
                .as_ref()
                .is_none_or(|project| Uuid::parse_str(project).is_ok_and(|id| !id.is_nil()))
            && sub.url == callback
            && sub.enabled
            && sub.verified
            && sub.revision > 0
            && (1..=16).contains(&sub.events.len())
            && sub.events.iter().all(|event| {
                event.len() <= 64
                    && event.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'.' | b'_' | b'-')
                    })
            })
    }
}

#[derive(sqlx::FromRow)]
struct Binding {
    id: Uuid,
    origin: String,
    callback: String,
    plugin_revision: i64,
    setup_digest: String,
    key_id: String,
    sealed_signer: Vec<u8>,
    subscription: Option<String>,
    workspace_id: Option<String>,
    project_id: Option<String>,
    subscription_revision: Option<i64>,
}

impl Binding {
    fn signer(&self, app: &App) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(visuals::open(
            &app.config,
            &self.key_id,
            self.id,
            &purpose(&self.origin, self.plugin_revision),
            &self.sealed_signer,
        )?);
        let key = std::str::from_utf8(&bytes)?;
        ensure!(super::hex(key, 64), "invalid stored webhook signer");
        Ok(Zeroizing::new(key.to_owned()))
    }

    fn active(&self, app: &App) -> Result<Option<Settings>> {
        let Some(subscription) = &self.subscription else {
            return Ok(None);
        };
        Ok(Some(Settings {
            subscription: subscription.clone(),
            workspace: self
                .workspace_id
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing workspace"))?,
            project: self.project_id.clone(),
            origin: self.origin.clone(),
            key: self.signer(app)?,
        }))
    }

    fn public(&self) -> serde_json::Value {
        json!({"workspaceId":self.workspace_id,"projectId":self.project_id,
            "subscriptionId":self.subscription,"revision":self.subscription_revision})
    }
}

fn purpose(origin: &str, revision: i64) -> String {
    format!("paws:webhook:setup:{revision}:{origin}")
}

fn callback(app: &App, id: Uuid) -> Result<String, ApiError> {
    let raw = &app.config.public_url;
    let origin = url::Url::parse(raw).map_err(|_| ApiError::internal())?;
    if origin.scheme() != "https"
        || origin.port().is_some()
        || origin.origin().ascii_serialization() != *raw
    {
        return Err(ApiError::bad(
            "Configure a public Hoot HTTPS origin before connecting webhooks.",
        ));
    }
    Ok(format!("{raw}{CALLBACK}/{id}"))
}

fn setup_workspace(token: &str) -> Option<&str> {
    let (workspace, secret) = token.strip_prefix("paws-whs1.")?.split_once('.')?;
    (workspace.len() == 26
        && workspace
            .bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
        && secret.len() == 43
        && opaque(secret))
    .then_some(workspace)
}

fn conflict() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "Another webhook setup is already pending or connected.",
    )
}

pub(super) fn routes() -> Router<App> {
    Router::new().route(
        "/api/integrations/paws/v1/webhooks/{id}",
        post(receiver).layer(DefaultBodyLimit::max(LIMIT)),
    )
}

pub(crate) async fn status(
    app: &App,
    target: &Target,
) -> Result<Json<serde_json::Value>, ApiError> {
    if app.paws_notifications.is_some() {
        return Ok(Json(json!({"state":"server_managed"})));
    }
    let state: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT CASE WHEN b.subscription IS NULL THEN 'pending' ELSE 'connected' END,
                b.project_id
         FROM paws_webhook_bindings b
         JOIN plugin_installations i ON i.team_id=b.team_id AND i.plugin_id=b.plugin_id
             AND i.state='enabled' AND i.revision=b.plugin_revision
         WHERE b.team_id=$1 AND b.generation=$2
           AND (b.subscription IS NOT NULL OR b.expires_at>clock_timestamp())
           AND b.callback=$3||b.id::text AND b.plugin_id=$4",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(format!("{}{CALLBACK}/", app.config.public_url))
    .bind(&target.id)
    .fetch_optional(&app.db)
    .await?;
    Ok(Json(match state {
        Some((state, project)) if state == "connected" => {
            json!({"state":state,"projectId":project})
        }
        Some((state, _)) => json!({"state":state}),
        None => json!({"state":"available"}),
    }))
}

async fn live_install(
    tx: &mut Transaction<'_, Postgres>,
    app: &App,
    target: &Target,
) -> Result<(), ApiError> {
    sqlx::query(
        "SELECT 1 FROM plugin_installations
                 WHERE team_id=$1 AND plugin_id=$2 AND revision=$3 AND state='enabled' FOR SHARE",
    )
    .bind(&app.config.team_id)
    .bind(&target.id)
    .bind(target.revision)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(conflict)?;
    Ok(())
}

pub(crate) async fn redeem(
    app: App,
    headers: HeaderMap,
    admin: auth::Session,
    target: Target,
    token: Zeroizing<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if app.paws_notifications.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Disable the environment-configured Paws webhook before connecting it in Hoot.",
        ));
    }
    let workspace =
        setup_workspace(&token).ok_or_else(|| ApiError::bad("Enter a valid Paws setup code."))?;
    let origin = &target.origin;
    let digest = format!("{:x}", Sha256::digest(token.as_bytes()));
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    live_install(&mut tx, &app, &target).await?;
    sqlx::query(
        "DELETE FROM paws_webhook_bindings WHERE team_id=$1 AND generation=$2
                 AND plugin_id=$3 AND (expires_at<=clock_timestamp() OR plugin_revision<>$4)",
    )
    .bind(team)
    .bind(generation)
    .bind(&target.id)
    .bind(target.revision)
    .execute(&mut *tx)
    .await?;
    let select = format!(
        "SELECT {FIELDS} FROM paws_webhook_bindings b WHERE team_id=$1 AND generation=$2 AND plugin_id=$3"
    );
    let binding: Option<Binding> = sqlx::query_as(&select)
        .bind(team)
        .bind(generation)
        .bind(&target.id)
        .fetch_optional(&mut *tx)
        .await?;
    let (id, endpoint, signer) = if let Some(binding) = binding {
        if binding.setup_digest != digest
            || binding.origin != *origin
            || binding.callback != callback(&app, binding.id)?
        {
            return Err(conflict());
        }
        if binding.subscription.is_some() {
            return Ok(Json(binding.public()));
        }
        (binding.id, binding.callback.clone(), binding.signer(&app)?)
    } else {
        let id = Uuid::new_v4();
        let endpoint = callback(&app, id)?;
        let signer: Zeroizing<String> = Zeroizing::new(
            rand::random::<[u8; 32]>()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        );
        let key = visuals::seal(
            &app.config,
            id,
            &purpose(origin, target.revision),
            signer.as_bytes(),
        )?;
        sqlx::query("INSERT INTO paws_webhook_bindings
            (team_id,generation,id,plugin_revision,origin,callback,setup_digest,key_id,sealed_signer,plugin_id,expires_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,clock_timestamp()+interval '15 minutes')")
            .bind(team).bind(generation).bind(id).bind(target.revision).bind(origin).bind(&endpoint)
            .bind(&digest).bind(&app.config.key_id).bind(key).bind(&target.id).execute(&mut *tx).await?;
        (id, endpoint, signer)
    };
    tx.commit().await?;

    // Fixed host path, HTTPS, no redirects or transparent retries. The code is
    // held only for this request. Paws verifies the callback while staged.
    let unreachable = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "Paws setup could not be reached. Retry with the same code.",
        )
    };
    let refused = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "The Paws server URL must be a public HTTPS address. Check the app destination.",
        )
    };
    let redeem = url::Url::parse(&format!("{origin}{REDEEM}")).map_err(|_| unreachable())?;
    crate::egress::admit(&redeem).map_err(|_| refused())?;
    let response = app
        .egress
        .post(redeem)
        .bearer_auth(token.as_str())
        .json(&json!({"url":endpoint,"secret":signer.as_str()}))
        .send()
        .await
        .map_err(|e| {
            if crate::egress::refused(&e) {
                refused()
            } else {
                unreachable()
            }
        })?;
    if response.status() != StatusCode::OK {
        let status = match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => StatusCode::UNPROCESSABLE_ENTITY,
            StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => StatusCode::CONFLICT,
            _ => StatusCode::BAD_GATEWAY,
        };
        return Err(ApiError::new(
            status,
            "Paws did not complete setup. Check the code and callback, then retry with the same code if it is still valid.",
        ));
    }
    let completed: Redeemed = decode(response).await?;
    if !completed.valid(&endpoint, workspace) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "Paws returned unexpected webhook settings.",
        ));
    }
    auth::require(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    live_install(&mut tx, &app, &target).await?;
    let sub = &completed.subscription;
    let changed=sqlx::query("UPDATE paws_webhook_bindings SET
            subscription=$1,workspace_id=$2,project_id=$3,subscription_revision=$4,expires_at=NULL
            WHERE team_id=$5 AND generation=$6 AND id=$7 AND plugin_revision=$8 AND setup_digest=$9
                AND plugin_id=$10 AND (expires_at>clock_timestamp() OR
                  (subscription=$1 AND workspace_id=$2 AND project_id IS NOT DISTINCT FROM $3 AND subscription_revision=$4))")
        .bind(&sub.id).bind(&completed.workspace_id).bind(&sub.project_id).bind(sub.revision)
        .bind(team).bind(generation).bind(id).bind(target.revision).bind(digest).bind(&target.id)
        .execute(&mut *tx).await?.rows_affected();
    if changed != 1 {
        return Err(conflict());
    }
    crate::audit(&mut tx, team, &admin.actor, "paws.webhook.setup").await?;
    tx.commit().await?;
    Ok(Json(
        json!({"workspaceId":completed.workspace_id,"projectId":sub.project_id,
        "subscriptionId":sub.id,"revision":sub.revision}),
    ))
}

async fn decode(mut response: reqwest::Response) -> Result<Redeemed, ApiError> {
    let failed = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "Paws returned an invalid setup response.",
        )
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if bytes.len().saturating_add(chunk.len()) > LIMIT {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

fn current_query(where_binding: &str) -> String {
    format!(
        "SELECT {FIELDS} FROM paws_webhook_bindings b
        JOIN plugin_installations i ON i.team_id=b.team_id AND i.plugin_id=b.plugin_id
          AND i.state='enabled' AND i.revision=b.plugin_revision
        WHERE b.team_id=$1 AND b.generation=$2 AND {where_binding}"
    )
}

async fn load(app: &App, id: Uuid) -> Result<Option<Binding>> {
    let stmt =
        current_query("b.id=$3 AND (b.subscription IS NOT NULL OR b.expires_at>clock_timestamp())");
    Ok(sqlx::query_as(&stmt)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(id)
        .fetch_optional(&app.db)
        .await?)
}

async fn receiver(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if app.paws_notifications.is_some() {
        return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
    }
    let Some(binding) = load(&app, id).await? else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if binding.callback != callback(&app, id)? {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    if let Some(s) = binding.active(&app)? {
        return receive_for(&app, &s, headers, body, true).await;
    }
    // The callback handle selects exactly one staged signer. The unsigned
    // subscription header is not trusted to bind this pending setup.
    let subscription = super::header(&headers, super::SUB).map_err(|_| ApiError::forbidden())?;
    if !opaque(subscription) {
        return Err(ApiError::forbidden());
    }
    let staged = Settings {
        subscription: subscription.to_owned(),
        workspace: String::new(),
        project: None,
        origin: binding.origin.clone(),
        key: binding.signer(&app)?,
    };
    receive_for(&app, &staged, headers, body, false).await
}

pub(super) async fn cleanup(app: &App) -> Result<()> {
    sqlx::query(
        "DELETE FROM paws_webhook_bindings WHERE team_id=$1 AND generation=$2
                 AND expires_at<=clock_timestamp()",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(super) struct CurrentOriginBinding {
    pub settings: Settings,
    pub revision: i64,
}

pub(super) async fn current_binding(app: &App, id: Uuid) -> Result<CurrentOriginBinding> {
    anyhow::ensure!(
        app.paws_notifications.is_none(),
        "use a paired notification binding"
    );
    let binding = load(app, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("notification binding is unavailable"))?;
    anyhow::ensure!(
        binding.callback == callback(app, id).map_err(|_| anyhow::anyhow!("callback changed"))?,
        "notification callback changed"
    );
    let settings = binding
        .active(app)?
        .ok_or_else(|| anyhow::anyhow!("notification binding is unverified"))?;
    let revision = binding
        .subscription_revision
        .ok_or_else(|| anyhow::anyhow!("missing subscription revision"))?;
    Ok(CurrentOriginBinding { settings, revision })
}

#[cfg(test)]
pub(super) async fn paired_origin_fixture(app: &App, s: &Settings) -> Uuid {
    let id = Uuid::new_v4();
    let hook = callback(app, id).unwrap();
    let key = visuals::seal(&app.config, id, &purpose(&s.origin, 1), s.key.as_bytes()).unwrap();
    sqlx::raw_sql("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES('T1','paws',encode(sha256('paws-fixture'::bytea),'hex'),'paws-fixture','fixture','return-fixture','embedded',true,'{}');
        INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state)
        VALUES('T1','paws',encode(sha256('paws-fixture'::bytea),'hex'),1,1,'enabled');")
        .execute(&app.db).await.unwrap();
    sqlx::query("INSERT INTO paws_webhook_bindings
        (team_id,generation,id,plugin_revision,origin,callback,setup_digest,key_id,sealed_signer,plugin_id,subscription,workspace_id,project_id,subscription_revision)
        VALUES($1,$2,$3,1,$4,$5,repeat('a',64),$6,$7,'paws',$8,$9,$10,9)")
        .bind(&app.config.team_id).bind(app.config.generation).bind(id)
        .bind(&s.origin).bind(&hook).bind(&app.config.key_id).bind(key)
        .bind(&s.subscription).bind(&s.workspace).bind(&s.project)
        .execute(&app.db).await.unwrap();
    id
}
pub(super) async fn drain(app: &App) -> Result<()> {
    if app.paws_notifications.is_some() {
        return Ok(());
    }
    let query = current_query("b.subscription IS NOT NULL");
    let bindings: Vec<Binding> = sqlx::query_as(&query)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_all(&app.db)
        .await?;
    for binding in bindings {
        if binding.callback
            == callback(app, binding.id).map_err(|_| anyhow::anyhow!("callback changed"))?
            && let Some(s) = binding.active(app)?
        {
            handoff_origin::drain(app, &s, Some(binding.id)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paws_webhooks::tests::{settings, signed};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    const WORKSPACE: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    #[test]
    fn validates_redeem_identity_and_exact_callback_and_project() {
        let token = format!("paws-whs1.{WORKSPACE}.{}", "a".repeat(43));
        assert_eq!(setup_workspace(&token), Some(WORKSPACE));
        assert_eq!(setup_workspace(&(token.clone() + ".suffix")), None);
        let callback = "https://hoot.example/api/integrations/paws/v1/webhooks/opaque";
        let payload = Redeemed {
            workspace_id: WORKSPACE.into(),
            subscription: Subscription {
                id: "subscription_1".into(),
                url: callback.into(),
                project_id: Some("9bc4329c-a68b-4dec-8a64-77deaf28873d".into()),
                events: vec!["pull_request.ready".into()],
                enabled: true,
                verified: true,
                revision: 2,
            },
        };
        assert!(payload.valid(callback, WORKSPACE));
        assert!(!payload.valid(callback, "other_workspace"));
        assert!(!payload.valid("https://wrong.example/callback", WORKSPACE));
        let mut workspace = serde_json::to_value(&payload).unwrap();
        workspace["subscription"]["projectId"] = serde_json::Value::Null;
        let decoded: Redeemed = serde_json::from_value(workspace.clone()).unwrap();
        assert!(decoded.valid(callback, WORKSPACE));
        assert_eq!(decoded.subscription.project_id, None);
        workspace["subscription"]
            .as_object_mut()
            .unwrap()
            .remove("projectId");
        assert!(serde_json::from_value::<Redeemed>(workspace.clone()).is_err());
        workspace["subscription"]["projectId"] = json!("not-a-project");
        assert!(
            !serde_json::from_value::<Redeemed>(workspace)
                .unwrap()
                .valid(callback, WORKSPACE)
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_signed_challenge_is_accepted_until_binding_is_finalized(db: sqlx::PgPool) {
        let app = crate::fixtures::app(db).await;
        let s = settings();
        let id = Uuid::new_v4();
        let hook = callback(&app, id).unwrap();
        let key = visuals::seal(&app.config, id, &purpose(&s.origin, 1), s.key.as_bytes()).unwrap();
        sqlx::raw_sql("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
            VALUES('T1','paws',encode(sha256('fixture'::bytea),'hex'),'fixture','fixture','test-webhook-setup','embedded',true,'{}');
            INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state)
            VALUES('T1','paws',encode(sha256('fixture'::bytea),'hex'),1,1,'enabled');")
            .execute(&app.db).await.unwrap();
        sqlx::query("INSERT INTO paws_webhook_bindings
            (team_id,generation,id,plugin_revision,origin,callback,setup_digest,key_id,sealed_signer,plugin_id,expires_at)
            VALUES($1,$2,$3,1,$4,$5,repeat('a',64),$6,$7,'paws',clock_timestamp()+interval '10 minutes')")
            .bind(&app.config.team_id).bind(app.config.generation).bind(id)
            .bind(&s.origin).bind(&hook).bind(&app.config.key_id).bind(key)
            .execute(&app.db).await.unwrap();

        let router = crate::web::router(app.clone());
        let now = chrono::Utc::now().timestamp();
        let test = br#"{"version":1,"id":"test","type":"webhook.test"}"#;
        let good_challenge = |signer| {
            let mut headers = signed(signer, "test", test, now);
            headers.insert(super::super::CHALLENGE, "challenge-1".parse().unwrap());
            headers
        };
        let request = |bytes: Vec<u8>, headers| {
            let mut req = Request::post(format!("{CALLBACK}/{id}"))
                .body(Body::from(bytes))
                .unwrap();
            *req.headers_mut() = headers;
            req
        };
        let mut wrong = settings();
        wrong.key = Zeroizing::new("b".repeat(64));
        assert_eq!(
            router
                .clone()
                .oneshot(request(test.to_vec(), good_challenge(&wrong)))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let test_response = router
            .clone()
            .oneshot(request(test.to_vec(), good_challenge(&s)))
            .await
            .unwrap();
        assert_eq!(test_response.status(), StatusCode::OK);
        assert_eq!(
            test_response.headers()[super::super::CHALLENGE],
            "challenge-1"
        );

        let event = crate::paws_webhooks::tests::issue_event();
        let bytes = serde_json::to_vec(&event).unwrap();
        let make_event = || {
            request(
                bytes.clone(),
                signed(&s, event["id"].as_str().unwrap(), &bytes, now),
            )
        };
        assert_eq!(
            router.clone().oneshot(make_event()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        sqlx::query(
            "UPDATE paws_webhook_bindings SET subscription=$1,workspace_id=$2,
            project_id=$3,subscription_revision=2,expires_at=NULL WHERE id=$4",
        )
        .bind(&s.subscription)
        .bind(&s.workspace)
        .bind(&s.project)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(
            router.clone().oneshot(make_event()).await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        sqlx::query("UPDATE paws_webhook_bindings SET project_id=NULL WHERE id=$1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        for (suffix, project, expected) in [
            (
                "other_workspace",
                json!("1fac05ef-ab3a-4809-a7e4-63e278b61a8f"),
                StatusCode::BAD_REQUEST,
            ),
            (
                "project_a",
                json!("1fac05ef-ab3a-4809-a7e4-63e278b61a8f"),
                StatusCode::ACCEPTED,
            ),
            (
                "project_b",
                json!("261c683e-fadd-498c-a563-a1cd15fae702"),
                StatusCode::ACCEPTED,
            ),
            (
                "no_project",
                serde_json::Value::Null,
                StatusCode::NO_CONTENT,
            ),
        ] {
            let mut event = event.clone();
            event["id"] = json!(suffix);
            event["project_id"] = project;
            if suffix == "other_workspace" {
                event["workspace_id"] = json!("wrong_workspace");
            }
            let bytes = serde_json::to_vec(&event).unwrap();
            let signature = signed(&s, suffix, &bytes, now);
            assert_eq!(
                router
                    .clone()
                    .oneshot(request(bytes, signature))
                    .await
                    .unwrap()
                    .status(),
                expected
            );
        }
        let recorded: Vec<String> = sqlx::query_scalar("SELECT project_id FROM paws_notification_events WHERE event_id IN ('other_workspace','project_a','project_b','no_project') ORDER BY event_id")
            .fetch_all(&app.db).await.unwrap();
        assert_eq!(
            recorded,
            [
                "1fac05ef-ab3a-4809-a7e4-63e278b61a8f",
                "261c683e-fadd-498c-a563-a1cd15fae702"
            ]
        );
        sqlx::query("UPDATE plugin_installations SET state='disabled' WHERE plugin_id='paws'")
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(
            router.oneshot(make_event()).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}
