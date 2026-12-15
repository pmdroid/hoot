//! Archives produced by the SDK CLI's queue scaffold. The second release
//! changes tool guidance, setup summary and two Markdown bodies.
use super::*;
use crate::{
    registry::{apply, load, skills},
    tools::{INVOCATION_VERSION, Invocation},
};
use sha2::{Digest, Sha256};

const FIRST: &[u8] = include_bytes!("../registry/queue.hoot");
const SECOND: &[u8] = include_bytes!("../registry/queue-new.hoot");
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn request(action: &str, expected: i64) -> Value {
    json!({"actor":"operator","action":action,"expected":expected,"plugin":"queue"})
}

fn release(action: &str, expected: i64, new: bool) -> Value {
    let mut r = request(action, expected);
    r["file"] = json!(if new {
        "src/registry/queue-new.hoot"
    } else {
        "src/registry/queue.hoot"
    });
    r["publisher"] = json!("sdk-fixture");
    r["reviewed_digest"] = json!(digest(if new { SECOND } else { FIRST }));
    r["approval"] = json!({"version":1,"plugins":{"queue":{"origins":["https://api.queue.example"],
        "operations":{"alerts":"read","items":"read"},"credential":{"kind":"api_key","headers":["X-Api-Key"]}}}});
    r
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn registry_upgrade_and_tombstones(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    p.connected().await?;
    let read = "SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY plugin_id,operation) FROM channel_grants g";
    let old: Value = sqlx::query_scalar(read).fetch_one(&db).await?;
    let credentials =
        "SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c";
    let encrypted: Value = sqlx::query_scalar(credentials).fetch_one(&db).await?;
    assert!(queue::admit(&p.app, &question(1, "U1", "investigate")).await?);
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0026_plugin_registry.sql"
    ))
    .execute(&db)
    .await?;
    sqlx::raw_sql(include_str!("../../migrations/0026_plugin_registry.sql"))
        .execute(&db)
        .await?;
    initialize(&p.app).await?;
    assert_eq!(
        old,
        sqlx::query_scalar::<_, Value>(read).fetch_one(&db).await?
    );
    assert_eq!(
        encrypted,
        sqlx::query_scalar::<_, Value>(credentials)
            .fetch_one(&db)
            .await?
    );
    let job = p.take(Stage::Read).await?;
    let before = queue::live_workspace(&p.app, &job).await?;
    let mut change = request("remove", 1);
    let id = before.approved().next().unwrap().plugin.clone();
    assert_eq!(skills(&p.app, &job, &id).await?["plugin"], id);
    change["plugin"] = json!(id);
    apply(&p.app, &change.to_string()).await?;
    let b = fixtures::app(db.clone()).await;
    settings::check(&b).await?;
    let active = load(&b, None).await?;
    assert!(active.setup.entry(&id).is_none());
    assert!(active.tools.registry.get(&id).is_err());
    assert!(
        !queue::live_workspace(&b, &job)
            .await?
            .approved()
            .any(|g| g.plugin == id)
    );
    change["action"] = json!("enable");
    change["expected"] = json!(2);
    apply(&b, &change.to_string()).await?;
    assert!(
        !queue::live_workspace(&p.app, &job)
            .await?
            .approved()
            .any(|g| g.plugin == id)
    );
    assert!(
        sqlx::query("UPDATE plugin_versions SET payload='bad'")
            .execute(&db)
            .await
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn untrusted_and_failed_activation(db: PgPool) -> Result<()> {
    let a = fixtures::app(db.clone()).await;
    let mut invalid = release("install", 0, false);
    invalid["approval"]["plugins"]["queue"]["origins"] = json!([]);
    assert!(apply(&a, &invalid.to_string()).await.is_err());
    let mut untrusted = release("install", 0, false);
    untrusted["reviewed_digest"] = Value::Null;
    apply(&a, &untrusted.to_string()).await?;
    assert!(apply(&a, &request("enable", 1).to_string()).await.is_err());
    assert!(load(&a, None).await?.installed.is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_history WHERE plugin_id='queue'")
            .fetch_one(&db)
            .await?,
        1
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn replicas_pin_retries_and_revoke_without_notifications(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    let a = &p.app;
    let mut b = fixtures::app(PgPool::connect_with((*db.connect_options()).clone()).await?).await;
    b.http = crate::broker::tests::client();
    b.slack = p.slack.clone();
    let mut listener = sqlx::postgres::PgListener::connect_with(&db).await?;
    listener.listen("hoot_plugins").await?;
    apply(a, &release("install", 0, false).to_string()).await?;
    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), listener.recv()).await??;
    assert_eq!(
        serde_json::from_str::<Value>(msg.payload())?,
        json!(["T1", "queue", 1])
    );
    drop(listener);
    let start = load(&b, None).await?;
    let schema = &start.setup.entry("queue").unwrap().revision;
    p.post(
        "/api/apps/setup/queue/save",
        json!({"revision":0,"schema_revision":schema,"auth":"queue",
        "credentials":{"action":"replace","fields":{"api_key":"fixture-secret-queue"}}}),
    )
    .await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
        SELECT team_id,generation,channel,scope_revision,'queue','shared','read','{}',ARRAY['queue'],1,true FROM channel_settings WHERE channel='C1'").execute(&db).await?;
    assert!(queue::admit(a, &question(1, "U1", "check items")).await?);
    let job = queue::claim(&b).await?.unwrap();
    let stable = skills(&b, &job, "queue").await?;
    let update = release("update", 1, true).to_string();
    let (x, y) = tokio::join!(apply(a, &update), apply(&b, &update));
    assert_ne!(x.is_ok(), y.is_ok(), "{x:?} {y:?}");
    let fresh = load(&b, None).await?;
    let second = &fresh.installed["queue"];
    assert_eq!(second.digest, digest(SECOND));
    assert_ne!(fresh.setup.entry("queue").unwrap().revision, *schema);
    for id in ["queue/overview", "queue/backlog"] {
        assert_ne!(stable["bodies"][id], fresh.skills["queue"]["bodies"][id]);
    }
    sqlx::query("UPDATE queue_runs SET lease_until=now()-interval '1 second' WHERE id=$1")
        .bind(job.id)
        .execute(&db)
        .await?;
    let retry = queue::claim(&b).await?.unwrap();
    assert_eq!(retry.id, job.id);
    assert_eq!(skills(&b, &retry, "queue").await?, stable);
    let mut pinned = load(&b, Some(&retry)).await?;

    let live = queue::live_workspace(&b, &retry).await?;
    let offer = pinned.tools.offer(&live);
    for id in ["queue/overview", "queue/backlog"] {
        assert!(offer.guidance().contains(id));
        assert!(
            !offer
                .guidance()
                .contains(stable["bodies"][id].as_str().unwrap())
        );
    }
    drop(offer);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", tcp.local_addr()?);
    let router = axum::Router::new().route(
        "/items",
        axum::routing::get(|h: HeaderMap| async move {
            assert_eq!(h["X-Api-Key"], "fixture-secret-queue");
            axum::Json(json!({"items":[1,2]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    // Release the cache's reference before redirecting only this job's HTTP.
    load(&b, None).await?;
    let tools = &mut Arc::get_mut(&mut pinned).unwrap().tools;
    Arc::get_mut(tools).unwrap().endpoint = Some(base.clone());
    b.tools = tools.clone();
    let setup = second.broker(&b, "queue", None).with_rewrite(&base);
    assert_eq!(
        setup
            .setup_read("queue", "shared", "items", json!({}), None)
            .await?,
        json!({"count":2})
    );
    let call = Invocation {
        plugin: "queue".into(),
        tool: "queue_items".into(),
        operation: "items".into(),
        revision: digest(FIRST),
        version: INVOCATION_VERSION,
        connection: Some("shared".into()),
        args: json!({}),
        capabilities: vec!["queue".into()],
        writes: false,
    };
    let mut rollback = request("rollback", 2);
    rollback["target"] = json!(digest(FIRST));
    let rollback = rollback.to_string();
    let (result, changed) =
        tokio::join!(worker::plugin(&b, &retry, &call, None), apply(a, &rollback));
    changed?;
    assert!(
        setup
            .setup_read("queue", "shared", "items", json!({}), None)
            .await
            .is_err()
    );
    assert_eq!(
        result
            .map_err(|_| anyhow::anyhow!("broker execution failed"))?
            .data,
        json!({"count":2})
    );
    assert_eq!(load(&b, None).await?.skills["queue"], stable);
    apply(a, &request("disable", 3).to_string()).await?;
    assert!(worker::plugin(&b, &retry, &call, None).await.is_err());
    assert!(skills(&b, &retry, "queue").await.is_err());
    let restarted = fixtures::app(db).await;
    assert!(
        !load(&restarted, None)
            .await?
            .installed
            .contains_key("queue")
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_to_another_publisher_needs_fresh_review(db: PgPool) -> Result<()> {
    let a = fixtures::app(db).await;
    apply(&a, &release("install", 0, false).to_string()).await?;
    let mut update = release("update", 1, true);
    update["publisher"] = json!("replacement");
    update["reviewed_digest"] = Value::Null;
    assert!(apply(&a, &update.to_string()).await.is_err());
    update["reviewed_digest"] = json!(digest(SECOND));
    apply(&a, &update.to_string()).await?;
    let mut rollback = request("rollback", 2);
    rollback["target"] = json!(digest(FIRST));
    assert!(apply(&a, &rollback.to_string()).await.is_err());
    rollback["reviewed_digest"] = json!(digest(FIRST));
    apply(&a, &rollback.to_string()).await?;
    assert_eq!(
        load(&a, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn embedded_read_upgrade_keeps_grants_and_secrets(db: PgPool) -> Result<()> {
    let p = Pilot::new(db.clone()).await?;
    let grants = "SELECT jsonb_agg(to_jsonb(g)-'updated_at' ORDER BY plugin_id,operation) FROM channel_grants g";
    let keys = "SELECT jsonb_agg(to_jsonb(c) ORDER BY provider) FROM connection_credentials c";
    let before: Value = sqlx::query_scalar(grants).fetch_one(&db).await?;
    let encrypted: Value = sqlx::query_scalar(keys).fetch_one(&db).await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/rollback/0026_plugin_registry.sql"
    ))
    .execute(&db)
    .await?;
    sqlx::raw_sql(include_str!("../../migrations/0026_plugin_registry.sql"))
        .execute(&db)
        .await?;
    let payload = include_bytes!("../../tests/fixtures/sentry-8ed7874.json").as_slice();
    let old = digest(payload);
    sqlx::query("INSERT INTO plugin_versions VALUES ('T1','sentry',$1,$2,'embedded',$1,'embedded',true,'null')").bind(&old).bind(payload).execute(&db).await?;
    sqlx::query("INSERT INTO plugin_installations VALUES ('T1','sentry',$1,1,1,'enabled')")
        .bind(&old)
        .execute(&db)
        .await?;
    initialize(&p.app).await?;
    initialize(&p.app).await?;
    let (version, revision, epoch, state): (String, i64, i64, String) = sqlx::query_as(
        "SELECT digest,revision,epoch,state FROM plugin_installations WHERE plugin_id='sentry'",
    )
    .fetch_one(&db)
    .await?;
    assert_ne!(version, old);
    assert_eq!((revision, epoch, state.as_str()), (2, 2, "enabled"));
    assert_eq!(
        before,
        sqlx::query_scalar::<_, Value>(grants)
            .fetch_one(&db)
            .await?
    );
    assert_eq!(
        encrypted,
        sqlx::query_scalar::<_, Value>(keys).fetch_one(&db).await?
    );
    p.ask(1, "U1", "sentry 5m").await?;
    assert_eq!(p.providers.reads.lock().unwrap().len(), 1);
    Ok(())
}
