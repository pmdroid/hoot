//! Detached archive signatures on every install and update path: the
//! operator command, a dashboard upload, a destination set during review,
//! an npm package and the update scheduler. Keys are generated per test.
use super::*;
use crate::registry::signature::{
    Rejected,
    tests::{Signer, policy},
};
use base64::{Engine, engine::general_purpose::STANDARD};

const STAGE: &str = "/api/apps/stage";
const REVIEW: &str = "/api/apps/review";
const INSTALLS: &str = "/api/apps/installs";
const LOCAL: &str = "Local archive";

/// The configuration an operator sets with `HOOT_PLUGIN_SIGNATURES`.
fn trusting(require: bool, publishers: &[(&str, &[&Signer])]) -> Arc<Config> {
    Arc::new(Config {
        plugin_signatures: policy(require, publishers),
        ..fixtures::config()
    })
}

fn local(bytes: &[u8], signature: Option<&[u8]>) -> Value {
    let mut body = json!({"kind":"local","bytes":STANDARD.encode(bytes)});
    if let Some(signature) = signature {
        body["signature"] = json!(STANDARD.encode(signature));
    }
    body
}

fn approve(review: &Value) -> Value {
    json!({"action":"approve","id":review["id"],"digest":review["digest"],"approve_capabilities":true})
}

async fn refused(p: &Pilot, body: Value, reason: Rejected) -> Result<()> {
    let reply = dashboard(
        &p.app,
        &p.headers,
        STAGE,
        Some(body),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    assert_eq!(reply["error"], reason.message());
    Ok(())
}

/// The signature record stored with each version of the fixture plugin.
async fn recorded(db: &PgPool, digest: &str) -> Result<Value> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(approval->'signature','null') FROM plugin_versions
         WHERE plugin_id='queue' AND digest=$1",
    )
    .bind(digest)
    .fetch_one(db)
    .await?)
}

struct Files(std::path::PathBuf);

impl Files {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("hoot-signatures-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
    fn write(&self, name: &str, bytes: &[u8]) -> Result<Value> {
        let path = self.0.join(name);
        std::fs::write(&path, bytes)?;
        Ok(json!(path))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn reason(error: &anyhow::Error) -> Option<&Rejected> {
    error.downcast_ref()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn operator_installs_and_updates_need_a_trusted_signature(db: PgPool) -> Result<()> {
    let (first, second, stranger) = (Signer::new(), Signer::new(), Signer::new());
    let files = Files::new()?;
    let mut a = fixtures::app(db.clone()).await;
    a.config = trusting(false, &[("sdk-fixture", &[&first])]);
    let install = release("install", 0, false);

    // A key is configured for the publisher, so the signature is mandatory.
    let error = apply(&a, &install.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Required));
    for (name, bytes) in [
        ("wrong-key.sig", stranger.sign(FIRST)),
        ("other-archive.sig", first.sign(SECOND)),
        ("short.sig", first.sign(FIRST)[..63].to_vec()),
        ("empty.sig", Vec::new()),
    ] {
        let mut bad = install.clone();
        bad["signature"] = files.write(name, &bytes)?;
        let error = apply(&a, &bad.to_string()).await.unwrap_err();
        assert_eq!(reason(&error), Some(&Rejected::Untrusted), "{name}");
    }
    // An oversized file is not a signature, and the archive must match it.
    let mut oversized = install.clone();
    oversized["signature"] = files.write("long.sig", &[0; 65])?;
    assert!(apply(&a, &oversized.to_string()).await.is_err());
    let mut signed = install.clone();
    signed["signature"] = files.write("plugin.hoot.sig", &first.sign(FIRST))?;
    let mut tampered = signed.clone();
    tampered["file"] = json!("src/registry/queue-new.hoot");
    tampered["reviewed_digest"] = json!(digest(SECOND));
    let error = apply(&a, &tampered.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Untrusted));
    // Only the host writes the record.
    let mut forged = signed.clone();
    forged["approval"]["signature"] = json!({"key":first.id(),"digest":digest(FIRST),"signature":STANDARD.encode(first.sign(FIRST))});
    assert!(apply(&a, &forged.to_string()).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM plugin_versions WHERE plugin_id='queue'"
        )
        .fetch_one(&db)
        .await?,
        0
    );

    assert_eq!(apply(&a, &signed.to_string()).await?, 1);
    assert_eq!(
        recorded(&db, &digest(FIRST)).await?,
        json!({"key":first.id(),"digest":digest(FIRST),"signature":STANDARD.encode(first.sign(FIRST))})
    );
    // The record sits beside the access approval and does not disturb it.
    assert_eq!(
        load(&a, None).await?.installed["queue"].digest,
        digest(FIRST)
    );

    // The operator later removes every key. The signed plugin still cannot be
    // replaced by an unsigned archive, from this or any other publisher.
    let mut open = a.clone();
    open.config = trusting(false, &[]);
    let update = release("update", 1, true);
    let error = apply(&open, &update.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::SignedBefore));
    let mut renamed = update.clone();
    renamed["publisher"] = json!("replacement");
    let error = apply(&open, &renamed.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::SignedBefore));
    // A signature that no configured key can verify is refused as well.
    let mut unverifiable = update.clone();
    unverifiable["signature"] = files.write("update.sig", &first.sign(SECOND))?;
    let error = apply(&open, &unverifiable.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Untrusted));

    // The publisher rotated its key. Only the key the operator trusts now counts.
    let mut rotated = a.clone();
    rotated.config = trusting(false, &[("sdk-fixture", &[&second])]);
    let error = apply(&rotated, &unverifiable.to_string())
        .await
        .unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Untrusted));
    let mut current = update.clone();
    current["signature"] = files.write("rotated.sig", &second.sign(SECOND))?;
    assert_eq!(apply(&rotated, &current.to_string()).await?, 2);
    assert_eq!(recorded(&db, &digest(SECOND)).await?["key"], second.id());
    assert_eq!(
        load(&rotated, None).await?.installed["queue"].digest,
        digest(SECOND)
    );

    // Rolling back reactivates an archive that was already admitted.
    let mut rollback = request("rollback", 2);
    rollback["target"] = json!(digest(FIRST));
    assert_eq!(apply(&rotated, &rollback.to_string()).await?, 3);
    assert_eq!(
        load(&rotated, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unsigned_archives_install_only_without_configured_keys(db: PgPool) -> Result<()> {
    let key = Signer::new();
    let files = Files::new()?;
    let a = fixtures::app(db.clone()).await;
    let (logs, _guard) = crate::telemetry::capture::Capture::start();
    // No keys are configured: a signature cannot be checked, so it is refused
    // rather than ignored.
    let mut signed = release("install", 0, false);
    signed["signature"] = files.write("plugin.hoot.sig", &key.sign(FIRST))?;
    let error = apply(&a, &signed.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Untrusted));
    // Unsigned archives install as before and carry no record.
    assert_eq!(
        apply(&a, &release("install", 0, false).to_string()).await?,
        1
    );
    assert_eq!(recorded(&db, &digest(FIRST)).await?, Value::Null);
    assert_eq!(apply(&a, &release("update", 1, true).to_string()).await?, 2);

    // The switch requires a signature from every publisher.
    let mut strict = a.clone();
    strict.config = trusting(true, &[]);
    let remove = request("remove", 2);
    apply(&strict, &remove.to_string()).await?;
    let mut other: Value = serde_json::from_slice(FIRST)?;
    other["manifest.json"]["version"] = json!("1.0.2");
    let bytes = serde_json::to_vec(&other)?;
    let mut later = release("install", 3, false);
    later["file"] = files.write("later.hoot", &bytes)?;
    later["reviewed_digest"] = json!(digest(&bytes));
    let error = apply(&strict, &later.to_string()).await.unwrap_err();
    assert_eq!(reason(&error), Some(&Rejected::Required));
    strict.config = trusting(true, &[("sdk-fixture", &[&key])]);
    later["signature"] = files.write("later.sig", &key.sign(&bytes))?;
    assert_eq!(apply(&strict, &later.to_string()).await?, 4);
    assert_eq!(recorded(&db, &digest(&bytes)).await?["key"], key.id());

    // Operators see every decision, and an unsigned install is a warning.
    let seen: Vec<_> = logs
        .named("plugins.signature")
        .into_iter()
        .map(|e| {
            let field = |name: &str| e.get(name).cloned().unwrap_or_default();
            [
                field("level"),
                field("outcome"),
                field("reason"),
                field("operation"),
                field("revision"),
            ]
            .join(" ")
        })
        .collect();
    assert_eq!(
        seen,
        [
            "WARN rejected untrusted_signature  ",
            "WARN unsigned  install 1",
            "WARN unsigned  update 2",
            "WARN rejected signature_required  ",
            "INFO verified  install 4",
        ]
    );
    logs.assert_safe(&[&key.id(), &digest(&bytes)]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn dashboard_uploads_carry_their_signature_through_review(db: PgPool) -> Result<()> {
    let (key, stranger) = (Signer::new(), Signer::new());
    let mut p = Pilot::new(db.clone()).await?;
    let trusted = trusting(false, &[(LOCAL, &[&key])]);
    let open = trusting(false, &[]);

    // Without keys the upload installs, and every result says it is unsigned.
    let unsigned = json!({"state":"unsigned"});
    let staged = p.post(STAGE, local(FIRST, None)).await?;
    assert_eq!(staged["signature"], unsigned);
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(review["signature"], unsigned);
    let done = p.post(INSTALLS, approve(&review)).await?;
    assert_eq!(done, json!({"revision":1,"signature":unsigned}));
    let list = dashboard(&p.app, &p.headers, INSTALLS, None, StatusCode::OK).await?;
    assert_eq!(list["installed"][0]["plugin"], "queue");
    assert!(list["installed"][0]["signature"].is_null());
    assert_eq!(recorded(&db, &digest(FIRST)).await?, Value::Null);
    // A signature is refused while no key could check it.
    refused(
        &p,
        local(SECOND, Some(&key.sign(SECOND))),
        Rejected::Untrusted,
    )
    .await?;

    // The operator configures a key for uploads. Unsigned or badly signed
    // archives no longer reach review.
    p.app.config = trusted.clone();
    refused(&p, local(SECOND, None), Rejected::Required).await?;
    for bad in [
        stranger.sign(SECOND),
        key.sign(FIRST),
        key.sign(SECOND)[1..].to_vec(),
        Vec::new(),
    ] {
        refused(&p, local(SECOND, Some(&bad)), Rejected::Untrusted).await?;
    }
    let mut garbled = local(SECOND, None);
    garbled["signature"] = json!("not base64");
    refused(&p, garbled, Rejected::Untrusted).await?;
    let mut tampered: Value = serde_json::from_slice(SECOND)?;
    tampered["manifest.json"]["setup"]["plugins"][0]["display_name"] = json!("Changed");
    let setup = &mut tampered["manifest.json"]["setup"]["plugins"][0];
    setup["revision"] = json!(settings::setup::manifest::revision(setup)?);
    refused(
        &p,
        local(&serde_json::to_vec(&tampered)?, Some(&key.sign(SECOND))),
        Rejected::Untrusted,
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_reviews")
            .fetch_one(&db)
            .await?,
        0
    );

    let verified = json!({"state":"verified","key":key.id()});
    let staged = p
        .post(STAGE, local(SECOND, Some(&key.sign(SECOND))))
        .await?;
    assert_eq!(staged["signature"], verified);
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(review["signature"], verified);
    assert_eq!(review["action"], "update");
    // The source evidence shown for review does not include the signature.
    assert!(review["evidence"].is_null());
    let list = dashboard(&p.app, &p.headers, INSTALLS, None, StatusCode::OK).await?;
    let pending = list["discovery"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["state"] == "pending")
        .unwrap();
    assert_eq!(pending["signature"], key.id());

    // The key is checked again at approval, with the settings of that moment.
    p.app.config = open.clone();
    let reply = dashboard(
        &p.app,
        &p.headers,
        INSTALLS,
        Some(approve(&review)),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    assert_eq!(reply["error"], Rejected::Untrusted.message());
    assert_eq!(
        load(&p.app, None).await?.installed["queue"].digest,
        digest(FIRST)
    );
    p.app.config = trusted.clone();
    let done = p.post(INSTALLS, approve(&review)).await?;
    assert_eq!(done, json!({"revision":2,"signature":verified}));
    assert_eq!(
        recorded(&db, &digest(SECOND)).await?,
        json!({"key":key.id(),"digest":digest(SECOND),"signature":STANDARD.encode(key.sign(SECOND))})
    );
    let list = dashboard(&p.app, &p.headers, INSTALLS, None, StatusCode::OK).await?;
    assert_eq!(list["installed"][0]["signature"], key.id());
    assert_eq!(
        load(&p.app, None).await?.installed["queue"].digest,
        digest(SECOND)
    );
    // Nothing but the source evidence is kept as provenance.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_provenance")
            .fetch_one(&db)
            .await?,
        0
    );

    // Once a release was signed, an unsigned replacement is refused even
    // after the operator removes the keys.
    let mut next: Value = serde_json::from_slice(SECOND)?;
    next["manifest.json"]["version"] = json!("1.0.2");
    let next = serde_json::to_vec(&next)?;
    p.app.config = open;
    refused(&p, local(&next, None), Rejected::SignedBefore).await?;
    p.app.config = trusted;
    let staged = p.post(STAGE, local(&next, Some(&key.sign(&next)))).await?;
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(p.post(INSTALLS, approve(&review)).await?["revision"], 3);

    // Rolling back to the archive admitted before keys existed stays possible
    // and is shown as unsigned.
    let rollback = p
        .post(
            STAGE,
            json!({"kind":"rollback","plugin":"queue","revision":3,"digest":digest(FIRST)}),
        )
        .await?;
    assert_eq!(rollback["signature"], unsigned);
    let review = p.post(REVIEW, json!({"id":rollback["id"]})).await?;
    assert_eq!(review["action"], "rollback");
    let done = p.post(INSTALLS, approve(&review)).await?;
    assert_eq!(done, json!({"revision":4,"signature":unsigned}));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_destination_set_during_review_keeps_the_upload_signature(db: PgPool) -> Result<()> {
    let key = Signer::new();
    let mut p = Pilot::new(db.clone()).await?;
    p.app.config = trusting(false, &[(LOCAL, &[&key])]);
    let mut package: Value = serde_json::from_slice(FIRST)?;
    let access = &mut package["manifest.json"]["access"]["plugins"][0];
    let marker = crate::broker::manifest::DESTINATION_ORIGIN;
    access["destination"] = json!({"label":"Queue service URL"});
    access["origins"] = json!([marker]);
    for op in access["operations"].as_object_mut().unwrap().values_mut() {
        op["origin"] = json!(marker);
    }
    let template = serde_json::to_vec(&package)?;
    let signature = key.sign(&template);
    let verified = json!({"state":"verified","key":key.id()});
    let bind = |review: &Value| json!({"id":review["id"],"destination":{"origin":"https://tenant.queue.example","digest":review["digest"]}});

    refused(&p, local(&template, None), Rejected::Required).await?;
    let staged = p.post(STAGE, local(&template, Some(&signature))).await?;
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(review["destinationField"]["label"], "Queue service URL");
    let bound = p.post(REVIEW, bind(&review)).await?;
    assert_eq!(bound["signature"], verified);
    assert_eq!(
        bound["evidence"],
        json!({"templateDigest":digest(&template)})
    );
    assert_ne!(bound["digest"], digest(&template));

    // The signature must belong to the upload this review was built from.
    let stored: Value = sqlx::query_scalar("SELECT evidence FROM plugin_reviews")
        .fetch_one(&db)
        .await?;
    let mut detached = stored.clone();
    detached["signature"]["digest"] = json!(digest(SECOND));
    for (evidence, status) in [
        (detached, StatusCode::CONFLICT),
        (
            json!({"templateDigest":digest(&template),"signature":"unchecked"}),
            StatusCode::CONFLICT,
        ),
    ] {
        sqlx::query("UPDATE plugin_reviews SET evidence=$1")
            .bind(&evidence)
            .execute(&db)
            .await?;
        dashboard(&p.app, &p.headers, INSTALLS, Some(approve(&bound)), status).await?;
    }
    sqlx::query("UPDATE plugin_reviews SET evidence=$1")
        .bind(&stored)
        .execute(&db)
        .await?;

    let done = p.post(INSTALLS, approve(&bound)).await?;
    assert_eq!(done, json!({"revision":1,"signature":verified}));
    let installed = bound["digest"].as_str().unwrap();
    // The record names the signed upload, and the release keeps the identity
    // of that upload.
    assert_eq!(
        recorded(&db, installed).await?,
        json!({"key":key.id(),"digest":digest(&template),"signature":STANDARD.encode(&signature)})
    );
    let (source, provenance): (String, Value) = sqlx::query_as(
        "SELECT v.release_source_digest,p.evidence FROM plugin_versions v
         JOIN plugin_provenance p USING(team_id,plugin_id,digest) WHERE v.digest=$1",
    )
    .bind(installed)
    .fetch_one(&db)
    .await?;
    assert_eq!(source, digest(&template));
    assert_eq!(provenance, json!({"templateDigest":digest(&template)}));
    assert_eq!(
        load(&p.app, None).await?.installed["queue"].digest,
        installed
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn package_installs_and_scheduled_updates_check_the_shipped_signature(
    db: PgPool,
) -> Result<()> {
    use crate::registry::{
        npm::tests::signed_package,
        updates::{claim, poll},
    };
    use axum::{extract::Path, response::IntoResponse, routing::get};
    use std::sync::Mutex;
    const NAME: &str = "@fixture/queue";
    let publisher = format!("npm:{NAME}");
    let (key, stranger) = (Signer::new(), Signer::new());
    let mut p = Pilot::new(db.clone()).await?;
    p.app.config = trusting(false, &[(publisher.as_str(), &[&key])]);

    // What the registry currently serves as the latest release.
    type Served = Arc<Mutex<(Value, Vec<u8>)>>;
    let served: Served = Default::default();
    let publish = |version: &str, bytes: &[u8], signature: Option<Vec<u8>>| -> Result<()> {
        let (tgz, sri) = signed_package(NAME, version, bytes, signature.as_deref())?;
        let tarball = format!("https://registry.npmjs.org/{NAME}/-/queue-{version}.tgz");
        let dist = json!({"_npmUser":{"name":"fixture"},"name":NAME,"version":version,"dist":{"integrity":sri,"tarball":tarball}});
        *served.lock().unwrap() = (dist, tgz);
        Ok(())
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (metadata, tarballs) = (served.clone(), served.clone());
    let router = axum::Router::new()
        .route(
            "/@fixture%2Fqueue/latest",
            get(move || async move { axum::Json(metadata.lock().unwrap().0.clone()) }),
        )
        .route(
            "/@fixture/queue/-/{file}",
            get(move |Path(_): Path<String>| async move {
                tarballs.lock().unwrap().1.clone().into_response()
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    p.app.http = crate::broker::tests::client();
    Arc::get_mut(&mut p.app.setup).unwrap().endpoint = Some(base);
    let npm = json!({"kind":"npm","name":NAME,"version":""});
    let verified = json!({"state":"verified","key":key.id()});

    // The package must ship a signature that a trusted key verifies.
    publish("1.0.0", FIRST, None)?;
    refused(&p, npm.clone(), Rejected::Required).await?;
    for bad in [stranger.sign(FIRST), key.sign(SECOND), vec![1; 12]] {
        publish("1.0.0", FIRST, Some(bad))?;
        refused(&p, npm.clone(), Rejected::Untrusted).await?;
    }
    publish("1.0.0", FIRST, Some(key.sign(FIRST)))?;
    let staged = p.post(STAGE, npm.clone()).await?;
    assert_eq!(staged["signature"], verified);
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(review["signature"], verified);
    assert_eq!(review["evidence"]["account"], "fixture");
    assert!(review["evidence"].get("signature").is_none());
    let done = p.post(INSTALLS, approve(&review)).await?;
    assert_eq!(done, json!({"revision":1,"signature":verified}));
    assert_eq!(recorded(&db, &digest(FIRST)).await?["key"], key.id());
    let provenance: Value = sqlx::query_scalar("SELECT evidence FROM plugin_provenance")
        .fetch_one(&db)
        .await?;
    assert!(provenance.get("signature").is_none());

    // The scheduler never offers an update that staging would refuse.
    let expire = "UPDATE plugin_checks SET due=now()-interval '1 second'";
    let state = "SELECT failures,candidate IS NOT NULL FROM plugin_checks";
    for (round, signature) in [None, Some(stranger.sign(SECOND)), Some(key.sign(FIRST))]
        .into_iter()
        .enumerate()
    {
        publish("1.0.1", SECOND, signature)?;
        sqlx::query(expire).execute(&db).await?;
        assert!(poll(&p.app, claim(&p.app).await?.unwrap()).await?);
        let (failures, offered): (i32, bool) = sqlx::query_as(state).fetch_one(&db).await?;
        assert_eq!((failures, offered), (round as i32 + 1, false));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_notices")
            .fetch_one(&db)
            .await?,
        0
    );
    publish("1.0.1", SECOND, Some(key.sign(SECOND)))?;
    sqlx::query(expire).execute(&db).await?;
    assert!(poll(&p.app, claim(&p.app).await?.unwrap()).await?);
    let (failures, offered): (i32, bool) = sqlx::query_as(state).fetch_one(&db).await?;
    assert_eq!((failures, offered), (0, true));

    // Approving the offered update checks the signature again.
    let update = json!({"kind":"update","plugin":"queue","digest":digest(SECOND),"revision":1});
    p.app.config = trusting(false, &[(publisher.as_str(), &[&stranger])]);
    refused(&p, update.clone(), Rejected::Untrusted).await?;
    p.app.config = trusting(false, &[(publisher.as_str(), &[&key])]);
    let staged = p.post(STAGE, update).await?;
    assert_eq!(staged["signature"], verified);
    let review = p.post(REVIEW, json!({"id":staged["id"]})).await?;
    assert_eq!(review["action"], "update");
    let done = p.post(INSTALLS, approve(&review)).await?;
    assert_eq!(done, json!({"revision":2,"signature":verified}));
    assert_eq!(
        recorded(&db, &digest(SECOND)).await?,
        json!({"key":key.id(),"digest":digest(SECOND),"signature":STANDARD.encode(key.sign(SECOND))})
    );
    assert_eq!(
        load(&p.app, None).await?.installed["queue"].digest,
        digest(SECOND)
    );
    server.abort();
    Ok(())
}
