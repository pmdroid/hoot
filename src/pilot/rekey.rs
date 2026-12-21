//! An encryption key rotation from start to finish: values sealed under the
//! first key keep opening once a second key is current, `hoot rekey` moves the
//! long-lived ones, and the first key can then leave the ring.
use super::*;
use crate::notes::Scope;
use crate::queue::history::rekey::fixtures as threads;
use crate::settings::rekey::fixtures as credentials;
use crate::{rekey, visuals};
use std::collections::BTreeMap;
use uuid::Uuid;

const GUIDANCE: &str = "Answer in one paragraph. marker heron-52";
const WORKSPACE: &str = "Write in British English. marker dunlin-63";
const MEMORY: &str = "# Checkout\nUses Redis. marker wren-17";
const QUESTION: &str = "Which queue backs checkout? marker kestrel-41";
const WAKE: &str = "Check the rollout again. marker plover-08";

/// Every sealed byte column the rotation rewrites, to compare runs.
async fn stored(app: &App) -> Result<Vec<Vec<u8>>> {
    let mut all = Vec::new();
    for query in [
        "SELECT ciphertext FROM connection_credentials ORDER BY provider",
        "SELECT ciphertext FROM plugin_credentials ORDER BY field_name",
        "SELECT ciphertext FROM plugin_grants",
        "SELECT ciphertext FROM plugin_oauth_clients",
        "SELECT sealed_grant FROM paws_member_grants",
        "SELECT sealed_signer FROM paws_webhook_bindings",
        "SELECT workspace_instructions FROM workspace WHERE workspace_instructions IS NOT NULL",
        "SELECT channel_instructions FROM channel_settings WHERE channel_instructions IS NOT NULL",
        "SELECT sealed_markdown FROM memory_documents",
        "SELECT sealed FROM thread_turns ORDER BY seq",
        "SELECT sealed FROM thread_wakes",
    ] {
        let rows: Vec<Vec<u8>> = sqlx::query_scalar(query).fetch_all(&app.db).await?;
        assert!(!rows.is_empty(), "{query}");
        all.extend(rows);
    }
    Ok(all)
}

async fn memory(app: &App) -> Result<String> {
    let scope = Scope::channel(app, "C1").unwrap();
    let mut db = app.db.acquire().await?;
    Ok(scope.read(app, &mut db).await.unwrap().markdown)
}

async fn get(p: &Pilot, path: &str) -> Result<Value> {
    let response = web::router(p.app.clone())
        .oneshot({
            let mut req = Request::get(path).body(Body::empty())?;
            req.headers_mut().extend(p.headers.clone());
            req
        })
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 1 << 20).await?,
    )?)
}

async fn member_grant(app: &App) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let purpose = crate::paws_links::grant_purpose("U2", 1, 1, "https://paws.example");
    let sealed = visuals::seal(&app.config, id, &purpose, b"member-grant-secret")?;
    sqlx::query(
        "INSERT INTO paws_member_grants(id,team_id,generation,actor,connection_revision,
           plugin_revision,origin,key_id,sealed_grant,expires_at)
         VALUES($1,$2,$3,'U2',1,1,'https://paws.example',$4,$5,now()+interval '30 days')",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&app.config.key_id)
    .bind(sealed)
    .execute(&app.db)
    .await?;
    Ok(id)
}

async fn webhook_signer(app: &App) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let purpose = crate::paws_webhooks::setup::purpose("https://paws.example", 1);
    let sealed = visuals::seal(&app.config, id, &purpose, b"webhook-signer-secret")?;
    sqlx::query(
        "INSERT INTO paws_webhook_bindings(team_id,generation,id,plugin_id,plugin_revision,origin,
           callback,setup_digest,key_id,sealed_signer,expires_at)
         VALUES($1,$2,$3,'paws',1,'https://paws.example','https://hoot.example/hook',
           repeat('0',64),$4,$5,now()+interval '1 hour')",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(id)
    .bind(&app.config.key_id)
    .bind(sealed)
    .execute(&app.db)
    .await?;
    Ok(id)
}

async fn webhook_signer_opens(app: &App, id: Uuid) -> Result<()> {
    let (key_id, sealed): (String, Vec<u8>) =
        sqlx::query_as("SELECT key_id,sealed_signer FROM paws_webhook_bindings WHERE id=$1")
            .bind(id)
            .fetch_one(&app.db)
            .await?;
    let purpose = crate::paws_webhooks::setup::purpose("https://paws.example", 1);
    let plain = visuals::open(&app.config, &key_id, id, &purpose, &sealed)?;
    assert_eq!(plain, b"webhook-signer-secret");
    Ok(())
}

async fn member_grant_opens(app: &App, id: Uuid) -> Result<()> {
    let (key_id, sealed): (String, Vec<u8>) =
        sqlx::query_as("SELECT key_id,sealed_grant FROM paws_member_grants WHERE id=$1")
            .bind(id)
            .fetch_one(&app.db)
            .await?;
    let purpose = crate::paws_links::grant_purpose("U2", 1, 1, "https://paws.example");
    let plain = visuals::open(&app.config, &key_id, id, &purpose, &sealed)?;
    assert_eq!(plain, b"member-grant-secret");
    Ok(())
}

/// Everything sealed before the rotation, read through its own reader.
async fn everything_opens(p: &Pilot, [grant, signer, wake]: [Uuid; 3]) -> Result<()> {
    credentials::open(&p.app).await?;
    member_grant_opens(&p.app, grant).await?;
    webhook_signer_opens(&p.app, signer).await?;
    assert_eq!(memory(&p.app).await?, MEMORY);
    assert_eq!(get(p, "/api/channels/C1").await?["instructions"], GUIDANCE);
    assert_eq!(
        get(p, "/api/workspace/guidance").await?["instructions"],
        WORKSPACE
    );
    assert_eq!(threads::wake_prompt(&p.app, wake).await?, WAKE);
    Ok(())
}

fn table<'a>(report: &'a rekey::Report, name: &str) -> &'a rekey::Table {
    report
        .tables
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the report"))
}

const REWRITTEN: [&str; 11] = [
    "connection_credentials",
    "plugin_credentials",
    "plugin_grants",
    "plugin_oauth_clients",
    "paws_member_grants",
    "paws_webhook_bindings",
    "channel_settings.channel_instructions",
    "workspace.workspace_instructions",
    "memory_documents",
    "thread_turns",
    "thread_wakes",
];

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_key_rotation_keeps_every_stored_value_readable(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;

    // Sealed under the first key, through the paths that normally write them.
    credentials::seal(&p.app).await?;
    let grant = member_grant(&p.app).await?;
    let pin = recall::seed(&p, MEMORY).await?;
    let signer = webhook_signer(&p.app).await?;
    let rev = get(&p, "/api/workspace/guidance").await?["revision"]
        .as_i64()
        .unwrap();
    p.post(
        "/api/workspace/guidance",
        json!({"revision": rev, "instructions": WORKSPACE}),
    )
    .await?;
    let rev = get(&p, "/api/channels/C1").await?["behavior_revision"]
        .as_i64()
        .unwrap();
    p.post(
        "/api/channels/C1/behavior",
        json!({"revision": rev, "instructions": GUIDANCE}),
    )
    .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Redis backs it."));
    p.ask(1, "U1", QUESTION).await?;
    let wake = threads::wake(&p.app, "C1", "100.000001", WAKE).await?;
    let sealed = [grant, signer, wake];
    let audience = threads::audience(&p.app, "U1")?;
    // A value that expires by itself and is never rewritten.
    let candidate = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO plugin_setup_candidates(id,team_id,session_id,plugin_id,connection_id,
           auth_choice,schema_revision,expires_at,key_id,nonce,ciphertext)
         VALUES($1,'T1','s','example','shared','key','1',now()+interval '10 minutes','key1',$2,$3)",
    )
    .bind(candidate)
    .bind(vec![0u8; 24])
    .bind(vec![0u8; 16])
    .execute(&p.app.db)
    .await?;
    everything_opens(&p, sealed).await?;
    let before = stored(&p.app).await?;

    // The second key becomes current and the first one stays for opening.
    p.app.config = Arc::new(fixtures::config().rotated("key2", [8; 32], true));
    everything_opens(&p, sealed).await?;
    // Identifiers derived from the first key do not move with the rotation.
    assert_eq!(Scope::channel(&p.app, "C1").unwrap().pin(pin.1), pin);
    assert_eq!(threads::audience(&p.app, "U1")?, audience);
    // The next turn still sees the thread stored before the rotation.
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Still Redis."));
    p.ask(2, "U1", "Is that still true?").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts.last().unwrap().to_string().contains("kestrel-41"));
    }

    // A dry run reports and changes nothing.
    let check = rekey::run(&p.app.db, &p.app.config, true).await?;
    assert!(check.dry_run);
    assert_eq!(check.unreadable(), 0);
    for name in REWRITTEN {
        let t = table(&check, name);
        assert!(t.keys.get("key1").copied().unwrap_or(0) > 0, "{name}");
        assert_eq!(t.resealed, 0, "{name}");
    }
    // The turn written after the rotation is already under the new key.
    assert!(table(&check, "thread_turns").keys["key2"] > 0);
    assert_eq!(
        stored(&p.app).await?[..before.len() - 1],
        before[..before.len() - 1]
    );
    let output = check.to_string();
    assert!(output.contains("key1") && output.contains("plugin_setup_candidates"));
    for secret in [
        "plugin-secret",
        "grant-secret",
        "heron-52",
        "wren-17",
        "dunlin-63",
    ] {
        assert!(!output.contains(secret));
    }

    // The real run moves every long-lived value.
    let moved = rekey::run(&p.app.db, &p.app.config, false).await?;
    assert_eq!(moved.unreadable(), 0);
    assert!(moved.on_older_keys(true).is_empty(), "{moved}");
    for name in REWRITTEN {
        let t = table(&moved, name);
        assert!(t.resealed > 0, "{name}");
        assert_eq!(t.keys.keys().collect::<Vec<_>>(), ["key2"], "{name}");
    }
    // The expiring value is counted and left alone.
    assert_eq!(
        moved.on_older_keys(false),
        BTreeMap::from([("key1".to_owned(), 1)])
    );
    let after = stored(&p.app).await?;
    assert!(after.iter().all(|sealed| !before.contains(sealed)));
    everything_opens(&p, sealed).await?;

    // A second run finds nothing left to do.
    let again = rekey::run(&p.app.db, &p.app.config, false).await?;
    assert_eq!(again.unreadable(), 0);
    assert!(again.tables.iter().all(|t| t.resealed == 0), "{again}");
    assert_eq!(stored(&p.app).await?, after);

    // While a value is still under the first key, removing it is reported.
    let retired = Arc::new(fixtures::config().rotated("key2", [8; 32], false));
    let problems = rekey::unusable(&p.app.db, &retired).await?;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("plugin_setup_candidates") && problems[0].contains("key1"));
    sqlx::query("DELETE FROM plugin_setup_candidates WHERE id=$1")
        .bind(candidate)
        .execute(&p.app.db)
        .await?;
    assert!(rekey::unusable(&p.app.db, &retired).await?.is_empty());

    // The first key leaves the ring. Everything opens with the second alone.
    p.app.config = retired;
    everything_opens(&p, sealed).await?;
    assert_eq!(Scope::channel(&p.app, "C1").unwrap().pin(pin.1), pin);
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Yes."));
    p.ask(3, "U1", "And now?").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(prompts.last().unwrap().to_string().contains("kestrel-41"));
    }
    let done = rekey::run(&p.app.db, &p.app.config, true).await?;
    assert_eq!(done.unreadable(), 0);
    assert!(done.to_string().contains("no rows remain on an older key"));
    assert!(done.on_older_keys(true).is_empty() && done.on_older_keys(false).is_empty());

    // Without the index key, stored memory is reported instead of looking empty.
    let mut forgetful = fixtures::config().rotated("key2", [8; 32], false);
    forgetful.older_keys = Default::default();
    let problems = rekey::unusable(&p.app.db, &forgetful).await?;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("HOOT_ENCRYPTION_INDEX_KEY"));
    let lost = rekey::run(&p.app.db, &forgetful, true).await?;
    assert!(table(&lost, "memory_documents").unreadable > 0);
    // The summary must not read as safe to retire a key.
    let output = lost.to_string();
    assert!(output.contains("Do not remove a key"));
    assert!(!output.contains("no rows remain on an older key"));
    Ok(())
}
