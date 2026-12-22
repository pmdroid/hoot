//! An installation whose bundled plugin is no longer compiled in. The listed
//! test id stands in for a bundle a newer build removed.
use super::*;
use crate::registry::retired::FIXTURE;
use sha2::{Digest, Sha256};

const ID: &str = FIXTURE.id;

/// Everything that belongs to another plugin, the workspace or the channels.
/// Startup and the retired uninstall must leave all of it unchanged.
const UNRELATED: &str = "SELECT jsonb_build_array(
    (SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c WHERE provider<>$1),
    (SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY channel,plugin_id,connection_id,operation)
       FROM channel_grants g WHERE plugin_id<>$1),
    (SELECT jsonb_agg(to_jsonb(i) ORDER BY plugin_id) FROM plugin_installations i WHERE plugin_id<>$1),
    (SELECT jsonb_agg(to_jsonb(s)-'updated_at' ORDER BY plugin_id,connection_id) FROM plugin_settings s WHERE plugin_id<>$1),
    (SELECT jsonb_agg(to_jsonb(c) ORDER BY plugin_id,connection_id,field_name) FROM plugin_credentials c
       WHERE plugin_id NOT IN ($1,$1 || ':settings')),
    (SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY plugin_id,connection_id) FROM plugin_grants g WHERE plugin_id<>$1),
    (SELECT jsonb_agg(to_jsonb(w)) FROM workspace w),
    (SELECT jsonb_agg(to_jsonb(s) ORDER BY channel) FROM channel_settings s))";

/// The retired plugin's stored settings, sealed credentials and grants.
const OWN: &str = "SELECT (SELECT count(*) FROM connection_credentials WHERE provider=$1)
    + (SELECT count(*) FROM channel_grants WHERE plugin_id=$1)
    + (SELECT count(*) FROM plugin_credentials WHERE plugin_id IN ($1,$1 || ':settings'))
    + (SELECT count(*) FROM plugin_settings WHERE plugin_id=$1)
    + (SELECT count(*) FROM plugin_grants WHERE plugin_id=$1)";

async fn send(p: &Pilot, path: &str, body: Option<Value>) -> Result<(StatusCode, Value)> {
    let mut req = match body {
        Some(body) => Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))?,
        None => Request::get(path).body(Body::empty())?,
    };
    req.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(req).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

/// The rows an older build left for an enabled bundled plugin: its embedded
/// release, settings, sealed credentials and an approved grant in C1.
async fn install_old_bundle(db: &PgPool) -> Result<()> {
    let payload = serde_json::to_vec(&json!({
        "plugin.js": "export default {}",
        "manifest.json": {
            "id": ID,
            "tools": {"version": 2, "providers": [{"id": ID, "tools": [
                {"name": "retired_fixture_search", "operation": "search", "access": "read", "capabilities": [ID]}
            ]}]},
            "setup": {"version": 1, "plugins": [{"id": ID, "display_name": "Retired fixture", "auth": []}]},
            "skills": {"plugin": ID}
        }
    }))?;
    let digest = format!("{:x}", Sha256::digest(&payload));
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ('T1',$1,$2,$3,'embedded',$2,'embedded',true,'null')")
        .bind(ID).bind(&digest).bind(&payload).execute(db).await?;
    sqlx::query("INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state) VALUES ('T1',$1,$2,1,1,'enabled')")
        .bind(ID).bind(&digest).execute(db).await?;
    let (nonce, sealed) = (vec![7_u8; 24], vec![9_u8; 32]);
    sqlx::query("INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext) VALUES ('T1',$1,1,'k',$2,$3)")
        .bind(ID).bind(&nonce).bind(&sealed).execute(db).await?;
    for plugin in [ID.to_owned(), format!("{ID}:settings")] {
        sqlx::query("INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
            VALUES ('T1',$1,'shared','token',1,'k',$2,$3)")
            .bind(plugin).bind(&nonce).bind(&sealed).execute(db).await?;
    }
    sqlx::query("INSERT INTO plugin_grants(team_id,plugin_id,connection_id,revision,key_id,nonce,ciphertext) VALUES ('T1',$1,'shared',1,'k',$2,$3)")
        .bind(ID).bind(&nonce).bind(&sealed).execute(db).await?;
    sqlx::query("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,auth_choice,settings,updated_by)
        VALUES ('T1',$1,'shared',1,$2,'token','{\"org\":\"acme\"}','U1')")
        .bind(ID).bind("a".repeat(64)).execute(db).await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
        SELECT team_id,generation,channel,scope_revision,$1,'shared','read','{}',ARRAY[$1],1,true FROM channel_settings WHERE channel='C1'")
        .bind(ID).execute(db).await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn retired_bundle_upgrades_cleanly_and_uninstalls_on_request(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    install_old_bundle(&db).await?;
    // A run queued by the older build pins the bundle it could use.
    let mut event = question(1, "U1", "What changed in the retired fixture?");
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    let pinned: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_pins WHERE plugin_id=$1")
        .bind(ID)
        .fetch_one(&db)
        .await?;
    assert_eq!(pinned, 1);
    // Without retirement the missing bundle fails snapshot validation, which
    // stops startup and every run.
    assert!(crate::registry::load(&p.app, None).await.is_err());
    let unrelated: Value = sqlx::query_scalar(UNRELATED)
        .bind(ID)
        .fetch_one(&db)
        .await?;
    let own: i64 = sqlx::query_scalar(OWN).bind(ID).fetch_one(&db).await?;
    assert_eq!(own, 6);

    // Startup disables it once and deletes nothing.
    initialize(&p.app).await?;
    initialize(&p.app).await?;
    settings::check(&p.app).await?;
    let (state, revision, epoch): (String, i64, i64) =
        sqlx::query_as("SELECT state,revision,epoch FROM plugin_installations WHERE plugin_id=$1")
            .bind(ID)
            .fetch_one(&db)
            .await?;
    assert_eq!((state.as_str(), revision, epoch), ("disabled", 2, 2));
    let history: Vec<(String, String)> = sqlx::query_as(
        "SELECT action,actor FROM plugin_history WHERE plugin_id=$1 ORDER BY revision",
    )
    .bind(ID)
    .fetch_all(&db)
    .await?;
    assert_eq!(history, [("retire".to_owned(), "system".to_owned())]);
    assert_eq!(
        own,
        sqlx::query_scalar::<_, i64>(OWN)
            .bind(ID)
            .fetch_one(&db)
            .await?
    );
    assert_eq!(
        unrelated,
        sqlx::query_scalar::<_, Value>(UNRELATED)
            .bind(ID)
            .fetch_one(&db)
            .await?
    );
    let view = crate::registry::load(&p.app, None).await?;
    assert!(!view.installed.contains_key(ID));
    assert!(view.setup.entry(ID).is_none());

    // A run admitted with its grant stops without a reply, as it would after
    // an admin disabled the plugin: its pinned grant is no longer live.
    let job = p.take(Stage::Read).await?;
    let live = queue::live_workspace(&p.app, &job).await?;
    assert!(live.approved().all(|g| g.plugin != ID));
    assert!(live.approved().any(|g| g.plugin == "github"));
    worker::process(&p.app, &job).await?;
    let stage: String = sqlx::query_scalar("SELECT stage::text FROM queue_runs WHERE id=$1")
        .bind(job.id)
        .fetch_one(&db)
        .await?;
    assert_eq!(stage, "cancelled");
    assert!(queue::claim(&p.app).await?.is_none());
    assert!(p.slack.sent.lock().unwrap().is_empty());

    // New runs never pin it, keep every other grant and are told where it moved.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("hoot_list_connections", json!({}))]),
        smart_reply("It moved to a native MCP connection."),
    ]);
    p.ask(2, "U1", "What changed in the retired fixture?")
        .await?;
    let pinned: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_pins WHERE plugin_id=$1")
        .bind(ID)
        .fetch_one(&db)
        .await?;
    assert_eq!(pinned, 1);
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let prompt = prompts.last().unwrap();
        assert!(prompt.to_string().contains(
            "Retired fixture moved from a bundled app to a native MCP connection and has no tools here"
        ));
        // The connection list names where it moved.
        let listed = prompt["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap()
            .to_string();
        assert!(listed.contains("replaced"));
        assert!(listed.contains("Retired fixture moved to a native MCP connection."));
        let tools = prompt["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        assert!(
            tools
                .iter()
                .all(|t| !t["function"]["name"].as_str().unwrap().contains(ID))
        );
        let posts = p.slack.sent.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert!(posts[0].3.contains("It moved to a native MCP connection."));
    }

    // A one-word command for it explains the move.
    p.configure(json!({"provider":"openrouter","model":"other/chat"}))
        .await?;
    failures::check(
        &p,
        3,
        ID,
        "integration_retired",
        &crate::registry::retired::moved("Retired fixture"),
    )
    .await?;
    p.configure(json!({"provider":"openrouter","model":"google/flash"}))
        .await?;

    // The dashboard lists it with its native replacement.
    let (status, installs) = send(&p, "/api/apps/installs", None).await?;
    assert_eq!(status, StatusCode::OK);
    let retired = installs["retired"].as_array().unwrap();
    assert_eq!(retired.len(), 1);
    let entry = &retired[0];
    assert_eq!(entry["plugin"], ID);
    assert_eq!(entry["name"], "Retired fixture");
    assert_eq!(entry["state"], "disabled");
    assert_eq!(entry["revision"], 2);
    assert_eq!(entry["stored"], true);
    assert_eq!(entry["channels"], json!(["C1"]));
    assert_eq!(entry["replacement"]["id"], FIXTURE.starter);
    assert_eq!(entry["replacement"]["name"], "Exa");
    assert!(
        installs["installed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["plugin"] != ID)
    );

    // The model switches above changed the workspace; compare from here.
    let unrelated: Value = sqlx::query_scalar(UNRELATED)
        .bind(ID)
        .fetch_one(&db)
        .await?;
    // It cannot be re-enabled, and an archive cannot take its identity.
    let (status, _) = send(
        &p,
        "/api/apps/installs",
        Some(json!({"action":"enable","plugin":ID,"revision":2})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let enable = json!({"actor":"operator","action":"enable","expected":2,"plugin":ID});
    assert!(
        crate::registry::apply(&p.app, &enable.to_string())
            .await
            .is_err()
    );
    // A stale revision changes nothing.
    let (status, _) = send(
        &p,
        "/api/apps/retired",
        Some(json!({"plugin":ID,"revision":1})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    // A compiled bundle is never handled as retired.
    let (status, _) = send(
        &p,
        "/api/apps/retired",
        Some(json!({"plugin":"github","revision":1})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        own,
        sqlx::query_scalar::<_, i64>(OWN)
            .bind(ID)
            .fetch_one(&db)
            .await?
    );

    // The admin's uninstall deletes only its stored settings, secrets and grants.
    let (status, done) = send(
        &p,
        "/api/apps/retired",
        Some(json!({"plugin":ID,"revision":2})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["revision"], 3);
    assert_eq!(done["deleted"], 6);
    assert_eq!(
        0,
        sqlx::query_scalar::<_, i64>(OWN)
            .bind(ID)
            .fetch_one(&db)
            .await?
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM plugin_installations WHERE plugin_id=$1")
            .bind(ID)
            .fetch_one(&db)
            .await?;
    assert_eq!(state, "removed");
    let unrelated_now: Value = sqlx::query_scalar(UNRELATED)
        .bind(ID)
        .fetch_one(&db)
        .await?;
    assert_eq!(unrelated, unrelated_now);
    let audited: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM audit_log WHERE action=$1 AND actor='U1')")
            .bind(format!("plugins.retired.uninstall.{ID}"))
            .fetch_one(&db)
            .await?;
    assert!(audited);
    let (_, installs) = send(&p, "/api/apps/installs", None).await?;
    assert_eq!(installs["retired"], json!([]));
    // Startup and runs stay healthy afterwards.
    initialize(&p.app).await?;
    settings::check(&p.app).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([smart_reply("Done.")]);
    p.ask(4, "U1", "Anything new?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert!(!prompts.last().unwrap().to_string().contains("Host note"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unlisted_embedded_bundle_missing_from_the_build_does_not_stop_startup(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    let payload = br#"{"manifest.json":{"id":"gone_bundle"}}"#.as_slice();
    let digest = format!("{:x}", Sha256::digest(payload));
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
        VALUES ('T1','gone_bundle',$1,$2,'embedded',$1,'embedded',true,'null')")
        .bind(&digest).bind(payload).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state) VALUES ('T1','gone_bundle',$1,4,2,'enabled')")
        .bind(&digest).execute(&db).await?;
    initialize(&p.app).await?;
    let row: (String, i64, i64) = sqlx::query_as(
        "SELECT state,revision,epoch FROM plugin_installations WHERE plugin_id='gone_bundle'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(row, ("disabled".to_owned(), 5, 5));
    crate::registry::load(&p.app, None).await?;
    // Listed without a replacement, and still uninstallable.
    let (_, installs) = send(&p, "/api/apps/installs", None).await?;
    let entry = &installs["retired"][0];
    assert_eq!(entry["plugin"], "gone_bundle");
    assert_eq!(entry["replacement"], Value::Null);
    assert_eq!(entry["stored"], false);
    let (status, done) = send(
        &p,
        "/api/apps/retired",
        Some(json!({"plugin":"gone_bundle","revision":5})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["deleted"], 0);
    Ok(())
}
