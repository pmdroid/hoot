//! Optional public RFC 7591 allocation; only an explicit admin request invokes it.
use super::*;

const CLAIM: &str = "INSERT INTO native_mcp_dcr_attempts
    (team_id,generation,resource,application_id,registration_endpoint)
 SELECT w.team_id,w.generation,$3,$4,$5 FROM workspace w
 WHERE w.team_id=$1 AND w.generation=$2 AND w.active
   AND NOT EXISTS(SELECT 1 FROM native_mcp_oauth_apps a
     WHERE a.team_id=w.team_id AND a.generation=w.generation AND a.id=$4)
   AND (SELECT count(*) FROM native_mcp_oauth_apps a
     WHERE a.team_id=w.team_id AND a.generation=w.generation)<$6
   AND (SELECT count(*) FROM native_mcp_dcr_attempts d
     WHERE d.team_id=w.team_id AND d.generation=w.generation)<$6
 ON CONFLICT DO NOTHING RETURNING application_id";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterPublic {
    id: Uuid,
    display_name: String,
    resource: String,
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    resource_metadata_url: Option<String>,
    scopes: Vec<String>,
}

fn uncertain() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "Hoot could not confirm automatic registration. It will not send the request again. Check registered apps or use a public client you register manually.",
    )
}
fn already_attempted() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "Automatic registration was already attempted for this server or the workspace registration limit was reached. Check registered apps or use manual setup.",
    )
}

pub(super) async fn register(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<RegisterPublic>,
) -> Result<Response, ApiError> {
    let admin = auth::require(&app, &headers, true).await?;
    let input = parse(body)?;
    let draft = Draft {
        display_name: input.display_name,
        endpoint: input.resource.clone(),
        auth: AuthDraft::None,
    }
    .validate()
    .map_err(|_| rejected())?;
    let resource = draft.endpoint();
    let registration = native_oauth::url(&input.registration_endpoint).map_err(|_| rejected())?;
    let issuer = native_oauth::url(&input.issuer).map_err(|_| rejected())?;
    if input.id.is_nil()
        || resource.as_str() != input.resource
        || input.resource.len() > 1024
        || registration.origin() != issuer.origin()
        || input.scopes.len() > 16
        || input
            .scopes
            .iter()
            .any(|scope| scope == "offline_access" || !native_oauth::valid_scope(scope))
        || input
            .scopes
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != input.scopes.len()
    {
        return Err(rejected());
    }
    let callback = redirect_uri(&app, input.id);
    native_oauth::url(&callback).map_err(|_| rejected())?;

    // A registered server's discovery is always a GET. An old/edited form
    // cannot redirect the POST or set scopes not in the reviewed metadata.
    let reviewed = match tokio::time::timeout(
        Duration::from_secs(18),
        discover_metadata(&app, &admin, resource),
    )
    .await
    .map_err(|_| rejected())?
    {
        Ok(value) => value,
        Err(error) => return network_error(error),
    };
    if reviewed["issuer"] != input.issuer
        || reviewed["authorization_endpoint"] != input.authorization_endpoint
        || reviewed["token_endpoint"] != input.token_endpoint
        || reviewed["registration_endpoint"] != input.registration_endpoint
        || reviewed["resource_metadata_url"] != json!(input.resource_metadata_url)
        || !input.scopes.iter().all(|scope| {
            reviewed["scopes_supported"]
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|value| value == scope))
        })
    {
        return Err(ApiError::bad(
            "OAuth metadata changed. Discover the settings again before registering.",
        ));
    }
    let pinned = {
        if let Err(error) = metadata_guard(&app, &admin, resource, &registration).await {
            return network_error(error);
        }
        tokio::time::timeout(Duration::from_secs(5), target(&registration))
            .await
            .map_err(|_| rejected())?
            .map_err(|_| rejected())?
    };
    let payload = registration_payload(&callback, &input.scopes);
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    check_egress(&mut tx, &app, resource).await?;
    check_egress(&mut tx, &app, &registration).await?;
    let taken: Option<Uuid> = sqlx::query_scalar(CLAIM)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(resource.as_str())
        .bind(input.id)
        .bind(registration.as_str())
        .bind(LIMIT)
        .fetch_optional(&mut *tx)
        .await?;
    if taken != Some(input.id) {
        return Err(already_attempted());
    }
    // Burn the attempt before this non-idempotent request. Neither a network
    // error nor a provider response we cannot safely use may release the claim.
    tx.commit().await?;
    metadata_guard(&app, &admin, resource, &registration)
        .await
        .map_err(|_| uncertain())?;
    let bytes = pinned
        .oauth_register(&payload)
        .await
        .map_err(|_| uncertain())?;
    let client_id = returned_id(&bytes, &callback, &input.scopes).map_err(|_| uncertain())?;
    metadata_guard(&app, &admin, resource, &registration)
        .await
        .map_err(|_| uncertain())?;
    let spec = Application {
        issuer: input.issuer,
        authorization_endpoint: input.authorization_endpoint,
        token_endpoint: input.token_endpoint,
        client_id,
        scopes: input.scopes,
        resource_metadata_url: input.resource_metadata_url,
    };
    save_application(
        &app,
        &admin,
        input.id,
        draft.display_name(),
        resource.as_str(),
        spec,
    )
    .await
    .map(IntoResponse::into_response)
    .map_err(|_| uncertain())
}

fn network_error(error: anyhow::Error) -> Result<Response, ApiError> {
    match error.downcast_ref::<OAuthNetworkBlocked>() {
        Some(blocked) => Ok(blocked_response(blocked)),
        None => Err(rejected()),
    }
}

fn registration_payload(callback: &str, scopes: &[String]) -> Value {
    let mut body = json!({
        "client_name":"Hoot",
        "redirect_uris":[callback],
        "token_endpoint_auth_method":"none",
        "grant_types":["authorization_code"],
        "response_types":["code"],
    });
    if !scopes.is_empty() {
        body["scope"] = json!(scopes.join(" "));
    }
    body
}

fn returned_id(raw: &[u8], callback: &str, scopes: &[String]) -> anyhow::Result<String> {
    let result: Value = serde_json::from_slice(raw)?;
    let client_id = result["client_id"]
        .as_str()
        .context("missing public client ID")?;
    let returned_scope = result
        .get("scope")
        .map(|value| value.as_str().context("invalid returned scopes"))
        .transpose()?
        .unwrap_or_default();
    let mut wanted: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let mut received: Vec<&str> = returned_scope.split_ascii_whitespace().collect();
    wanted.sort_unstable();
    received.sort_unstable();
    ensure!(
        (1..=256).contains(&client_id.len())
            && client_id.bytes().all(|b| b.is_ascii_graphic())
            && result["redirect_uris"] == json!([callback])
            && result["token_endpoint_auth_method"] == "none"
            && result["grant_types"] == json!(["authorization_code"])
            && result["response_types"] == json!(["code"])
            && result.get("client_secret").is_none()
            && result.get("registration_access_token").is_none()
            && received == wanted,
        "OAuth provider changed the reviewed public client"
    );
    Ok(client_id.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_oauth_dcr_verifies_only_exact_public_client_and_callback() -> anyhow::Result<()> {
        let cb = "https://hoot.example.test/auth/mcp/fixed/callback";
        let scopes = vec!["read".to_owned()];
        let mut good = registration_payload(cb, &scopes);
        good["client_id"] = json!("public");
        assert_eq!(
            returned_id(&serde_json::to_vec(&good)?, cb, &scopes)?,
            "public"
        );
        for (key, value) in [
            (
                "redirect_uris",
                json!(["https://elsewhere.example.test/callback"]),
            ),
            ("token_endpoint_auth_method", json!("client_secret_post")),
            (
                "grant_types",
                json!(["authorization_code", "refresh_token"]),
            ),
            ("client_secret", json!("never accept")),
            ("registration_access_token", json!("never accept")),
            ("scope", json!("read write")),
        ] {
            let mut changed = good.clone();
            changed[key] = value;
            assert!(
                returned_id(&serde_json::to_vec(&changed)?, cb, &scopes).is_err(),
                "{key}"
            );
        }
        assert!(registration_payload(cb, &[]).get("scope").is_none());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn native_oauth_dcr_reserves_one_concurrent_provider_attempt(
        db: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO workspace(team_id,generation,active) VALUES ('TEST',1,true)")
            .execute(&db)
            .await?;
        let attempt = |id| {
            sqlx::query_scalar::<_, Uuid>(CLAIM)
                .bind("TEST")
                .bind(1_i64)
                .bind("https://mcp.example.test/tools")
                .bind(id)
                .bind("https://issuer.example.test/register")
                .bind(LIMIT)
                .fetch_optional(&db)
        };
        let (a, b) = tokio::try_join!(attempt(Uuid::new_v4()), attempt(Uuid::new_v4()))?;
        assert_ne!(
            a.is_some(),
            b.is_some(),
            "only one caller can send a provider POST"
        );
        assert!(
            attempt(Uuid::new_v4()).await?.is_none(),
            "uncertain outcome does not release the claim"
        );
        Ok(())
    }
}
