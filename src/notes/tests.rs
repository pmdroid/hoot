mod dashboard;
use super::maintenance::{Draft, mark_forgotten, purge, rebuild};
use super::store::Store;
use super::*;
use crate::{fixtures, worker::TEST_MAINTENANCE as WORKER};
use chrono::Duration;

const PATH: &str = "services/goembed.md";

fn scope(channel: &str, revision: i64) -> Scope {
    Scope::Channel {
        channel: channel.into(),
        revision,
    }
}
fn audience_as<'a>(scope: &'a Scope, actor: &'a str) -> Audience<'a> {
    Audience {
        scope,
        actor,
        pinned: None,
    }
}
fn audience(scope: &Scope) -> Audience<'_> {
    audience_as(scope, "U2")
}
fn draft(expected: Option<(Uuid, i64)>) -> Draft {
    Draft {
        expected,
        link: None,
        title: "Checkout ownership".into(),
        markdown: "**Checkout** belongs to the synthetic team.".into(),
        expires_at: Utc::now() + Duration::days(7),
    }
}
async fn setup(db: PgPool) -> (App, Source) {
    let app = fixtures::app(db).await;
    sqlx::raw_sql("UPDATE workspace SET active=true,channel='C1',scope_revision=1,linear_scope='workspace',project_id='42',tools=true;
        INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
        VALUES ('T1',1,'C1','one',true,1,'mentions','{}'),('T1',1,'C3','three',true,2,'mentions','{}')")
        .execute(&app.db).await.unwrap();
    let w: Workspace = sqlx::query_as("SELECT * FROM channel_workspace WHERE channel='C1'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let source = Source {
        scope: scope("C1", 1),
        run: Uuid::new_v4(),
        actor: None,
        grants: vec![w.grant("linear", Access::Read).unwrap().clone()],
        team_id: "T1".into(),
        app_id: "A1".into(),
        generation: 1,
        event_micros: None,
        verified_at: Utc::now(),
        expires_at: Utc::now() + Duration::days(2),
    };
    (app, source)
}
async fn write(app: &App, s: &Source, expected: Option<(Uuid, i64)>) -> (Uuid, i64) {
    let a = audience(&s.scope);
    let t = WORKER.admit(app, &a, PATH, s.clone()).await.unwrap();
    WORKER.publish(app, &a, &t, draft(expected)).await.unwrap()
}

#[test]
fn durable_notes_persist_by_default_and_can_expire() {
    let mut config = fixtures::config();
    let now = Utc::now();
    assert!(durable_expiry(&config, now) > now + Duration::days(36500));
    config.notes.retention_days = 30;
    assert_eq!(durable_expiry(&config, now), now + Duration::days(30));
}

#[test]
fn logical_paths_and_namespaces() {
    for p in [
        PATH,
        "architecture/repositories.md",
        "incidents/latency.md",
        "decisions/database.md",
        "runbooks/staging.md",
    ] {
        assert!(valid_path(p))
    }
    for p in [
        "MEMORY.md",
        "SKILL.md",
        "../x.md",
        "/a/b.md",
        "a//b.md",
        "a/../b.md",
        "a/b%20.md",
        "a/b.md#x",
        "a/b.md\n",
        "a/b\\c.md",
        "a/SKILL.md",
        "https://x/y.md",
    ] {
        assert!(!valid_path(p))
    }
    let mut keys = std::collections::HashSet::new();
    for s in [
        scope("C1", 1),
        scope("C1", 2),
        scope("C3", 1),
        Scope::Personal {
            sender: "U1".into(),
            account: "a".into(),
        },
        Scope::Personal {
            sender: "U1".into(),
            account: "b".into(),
        },
        Scope::Personal {
            sender: "U2".into(),
            account: "a".into(),
        },
    ] {
        assert!(keys.insert(s.key(&fixtures::config()).unwrap()));
    }
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn index_history_and_live_restrictions(db: PgPool) {
    let (app, mut s) = setup(db).await;
    let channel = s.scope.clone();
    let a = audience(&channel);
    let mut head = write(&app, &s, None).await;
    for _ in 0..6 {
        s.run = Uuid::new_v4();
        head = write(&app, &s, Some(head)).await;
    }
    let file = a.read(&app, PATH).await.unwrap().unwrap();
    assert_eq!(file.history.len(), 6);
    assert_eq!(file.current.revision, head.1);
    assert_eq!(file.current.sources.len(), 7);
    assert_eq!(file.history[0].revision, head.1 - 1);
    let index = a.index(&app).await.unwrap();
    assert!(index.starts_with("# MEMORY.md\n- [Checkout ownership](services/goembed.md)"));
    assert!(index.contains("topic: services") && index.contains("Checkout"));
    assert_eq!(a.search(&app, "SYNTHETIC").await.unwrap().len(), 1);
    let other = scope("C3", 2);
    assert!(audience(&other).search(&app, "").await.unwrap().is_empty());
    assert!(matches!(
        WORKER.admit(&app, &audience(&other), PATH, s.clone()).await,
        Err(Error::Denied)
    ));
    let dm = Scope::Personal {
        sender: "U2".into(),
        account: "a".into(),
    };
    assert_eq!(audience(&dm).index(&app).await, Err(Error::Denied));
    assert_eq!(
        Audience { actor: "U9", ..a }.index(&app).await,
        Err(Error::Denied)
    );
    s.run = Uuid::new_v4();
    let pending = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    sqlx::query("UPDATE channel_grants SET approved=false WHERE plugin_id='linear'")
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(a.index(&app).await.unwrap(), "# MEMORY.md\n");
    assert!(a.read(&app, PATH).await.unwrap().is_none());
    assert!(a.search(&app, "checkout").await.unwrap().is_empty());
    assert_eq!(
        WORKER.publish(&app, &a, &pending, draft(Some(head))).await,
        Err(Error::Denied)
    );
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn race_restart_rollback_and_purge(db: PgPool) {
    let (app, mut s) = setup(db).await;
    let channel = s.scope.clone();
    let a = audience(&channel);
    let first = write(&app, &s, None).await;
    assert!(matches!(
        WORKER.admit(&app, &a, PATH, s.clone()).await,
        Err(Error::Conflict)
    ));
    s.run = Uuid::new_v4();
    let one = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    s.run = Uuid::new_v4();
    let two = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    let replica = fixtures::app(app.db.clone()).await;
    let (x, y) = tokio::join!(
        WORKER.publish(&app, &a, &one, draft(Some(first))),
        WORKER.publish(&replica, &a, &two, draft(Some(first)))
    );
    assert!(matches!(
        (&x, &y),
        (Ok((_, 2)), Err(Error::Conflict)) | (Err(Error::Conflict), Ok((_, 2)))
    ));
    let current = a.read(&replica, PATH).await.unwrap().unwrap();
    assert_eq!(current.id, first.0);
    assert_eq!(current.history.len(), 1);
    let loser = if x.is_err() { &one } else { &two };
    // A failed CAS must roll back consumption of the pending receipt.
    let third = WORKER
        .publish(&replica, &a, loser, draft(Some((first.0, 2))))
        .await
        .unwrap();
    assert_eq!(third.1, 3);
    assert_eq!(
        WORKER.publish(&app, &a, loser, draft(Some(third))).await,
        Err(Error::Conflict)
    );
    s.run = Uuid::new_v4();
    let pending = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    purge(&replica, &channel).await.unwrap();
    assert_eq!(
        WORKER.publish(&app, &a, &pending, draft(None)).await,
        Err(Error::Conflict)
    );
    assert!(matches!(
        WORKER.admit(&app, &a, PATH, s.clone()).await,
        Err(Error::Conflict)
    ));
    assert_eq!(a.index(&app).await.unwrap(), "# MEMORY.md\n");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_operations")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let mut fresh = s;
    fresh.run = Uuid::new_v4();
    fresh.verified_at = now;
    fresh.expires_at = now + Duration::hours(1);
    fresh.event_micros = Some(2);
    let path = "services/forgotten.md";
    let ticket = WORKER.admit(&app, &a, path, fresh.clone()).await.unwrap();
    let head = WORKER
        .publish(
            &app,
            &a,
            &ticket,
            Draft {
                expires_at: durable_expiry(&app.config, Utc::now()),
                ..draft(None)
            },
        )
        .await
        .unwrap();
    fresh.run = Uuid::new_v4();
    let pending = WORKER.admit(&app, &a, path, fresh.clone()).await.unwrap();
    let key = channel.key(&app.config).unwrap();
    let file = a.read(&app, path).await.unwrap().unwrap();
    let mut tx = app.db.begin().await.unwrap();
    maintenance::lock(&mut tx, &key).await.unwrap();
    mark_forgotten(&app, &mut tx, &key, &file, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(a.read(&app, path).await.unwrap().is_none());
    sqlx::raw_sql("CREATE FUNCTION deny_note_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'blocked'; END $$;
        CREATE TRIGGER deny_note_delete BEFORE DELETE ON note_files FOR EACH ROW EXECUTE FUNCTION deny_note_delete()")
        .execute(&app.db).await.unwrap();
    assert!(cleanup(&app.db).await.is_err());
    assert!(a.read(&app, path).await.unwrap().is_none());
    assert!(matches!(
        WORKER
            .publish(
                &app,
                &a,
                &pending,
                Draft {
                    expected: Some(head),
                    ..draft(None)
                }
            )
            .await,
        Err(Error::Conflict) | Err(Error::Denied)
    ));
    let replica = fixtures::app(app.db.clone()).await;
    sqlx::raw_sql("DROP TRIGGER deny_note_delete ON note_files; DROP FUNCTION deny_note_delete()")
        .execute(&app.db)
        .await
        .unwrap();
    cleanup(&app.db).await.unwrap();
    for sql in [
        "SELECT count(*) FROM note_files WHERE id=$1",
        "SELECT count(*) FROM note_revisions WHERE file_id=$1",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(sql)
                .bind(file.id)
                .fetch_one(&app.db)
                .await
                .unwrap(),
            0
        );
    }
    let later: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&app.db)
        .await
        .unwrap();
    fresh.run = Uuid::new_v4();
    fresh.verified_at = later;
    fresh.expires_at = later + Duration::hours(1);
    fresh.event_micros = Some(3);
    let ticket = WORKER.admit(&replica, &a, path, fresh).await.unwrap();
    WORKER
        .publish(
            &replica,
            &a,
            &ticket,
            Draft {
                expires_at: durable_expiry(&app.config, Utc::now()),
                ..draft(None)
            },
        )
        .await
        .unwrap();
    assert!(a.read(&replica, path).await.unwrap().is_some());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tampering_fails_closed_and_rollback_removes_storage(db: PgPool) {
    let (app, s) = setup(db).await;
    write(&app, &s, None).await;
    // Records owned by the rest of Hoot must survive a memory-schema rollback.
    let event = crate::Event {
        team_id: "T1".into(),
        event_id: "EvRollback".into(),
        channel: "C1".into(),
        actor: "U2".into(),
        ts: "100.000001".into(),
        root: "100.000001".into(),
        text: "Pre-upgrade question".into(),
        mention: true,
    };
    assert!(crate::queue::admit(&app, &event).await.unwrap());
    sqlx::query("INSERT INTO dashboard_owner(team_id,actor,name) VALUES('T1','U1','one')")
        .execute(&app.db)
        .await
        .unwrap();
    let run_id: Uuid = sqlx::query_scalar("SELECT id FROM queue_runs WHERE ts='100.000001'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    async fn snapshot(db: &sqlx::PgPool, run: Uuid) -> (i64, i64, i64, i64, String) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM workspace), (SELECT count(*) FROM channel_grants),
                    (SELECT count(*) FROM channel_settings), (SELECT count(*) FROM dashboard_owner),
                    (SELECT text FROM queue_runs WHERE id=$1)",
        )
        .bind(run)
        .fetch_one(db)
        .await
        .unwrap()
    }
    let before = snapshot(&app.db, run_id).await;
    assert_eq!(before.4, "Pre-upgrade question");
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT sealed FROM note_files")
        .fetch_one(&app.db)
        .await
        .unwrap();
    for marker in [PATH, "synthetic", "Checkout", "workspace"] {
        assert!(!String::from_utf8_lossy(&sealed).contains(marker))
    }
    sqlx::query("UPDATE note_files SET sealed=set_byte(sealed,30,get_byte(sealed,30)#1)")
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(audience(&s.scope).index(&app).await, Err(Error::Storage));
    // Rolling back only the memory extensions preserves both the existing
    // encrypted note files and every pre-upgrade service record.
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/rollback/0046_memory_consolidation.sql"),
        "\n",
        include_str!("../../migrations/rollback/0045_memory_retention.sql"),
        "\n",
        include_str!("../../migrations/rollback/0044_memory_index.sql"),
        "\n",
        include_str!("../../migrations/rollback/0042_memory_tree.sql")
    ))
    .execute(&app.db)
    .await
    .unwrap();
    assert_eq!(snapshot(&app.db, run_id).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        1
    );
    sqlx::raw_sql(include_str!("../../migrations/rollback/0023_notes.sql"))
        .execute(&app.db)
        .await
        .unwrap();
    crate::MIGRATIONS.run(&app.db).await.unwrap();
    assert_eq!(
        audience(&s.scope).index(&app).await.unwrap(),
        "# MEMORY.md\n"
    );
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn source_expiry_removes_every_copy(db: PgPool) {
    let (app, mut s) = setup(db).await;
    let a = audience(&s.scope);
    let durable = durable_expiry(&app.config, Utc::now());
    // A new durable file stays readable after its raw source turn expires.
    s.expires_at = Utc::now() + Duration::seconds(1);
    let t = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    let head = WORKER
        .publish(
            &app,
            &a,
            &t,
            Draft {
                expires_at: durable,
                ..draft(None)
            },
        )
        .await
        .unwrap();
    s.run = Uuid::new_v4();
    let t = WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    WORKER
        .publish(
            &app,
            &a,
            &t,
            Draft {
                expected: Some(head),
                expires_at: durable,
                ..draft(None)
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    let file = a.read(&app, PATH).await.unwrap().unwrap();
    assert_eq!((file.current.revision, file.history.len()), (2, 1));
    assert!(matches!(
        WORKER.admit(&app, &a, PATH, s.clone()).await,
        Err(Error::Denied)
    ));
    cleanup(&app.db).await.unwrap();
    assert_eq!(
        a.read(&app, PATH).await.unwrap().unwrap().current.revision,
        2
    );

    // An explicitly temporary file still expires on its recorded schedule.
    let temp = "services/temporary.md";
    s.expires_at = Utc::now() + Duration::seconds(5);
    s.run = Uuid::new_v4();
    let t = WORKER.admit(&app, &a, temp, s.clone()).await.unwrap();
    WORKER
        .publish(
            &app,
            &a,
            &t,
            Draft {
                expires_at: Utc::now() + Duration::seconds(1),
                ..draft(None)
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    assert!(a.read(&app, temp).await.unwrap().is_none());
    cleanup(&app.db).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files WHERE expires_at<=now()")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );

    // An expired legacy row stays absent even before cleanup removes it.
    let key = s.scope.key(&app.config).unwrap();
    let old = legacy_file(
        "services/legacy.md",
        "Legacy body",
        Source {
            expires_at: Utc::now() - Duration::days(1),
            ..s.clone()
        },
        Utc::now() - Duration::days(31),
    );
    seed_legacy(&app, &key, &old).await;
    assert!(a.read(&app, "services/legacy.md").await.unwrap().is_none());
    cleanup(&app.db).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files WHERE id=$1")
            .bind(old.id)
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );
}

#[test]
fn rejects_transcripts_credentials_and_markdown_in_index_titles() {
    for markdown in [
        "User: a question\nAssistant: a response",
        "Bearer synthetic",
        "xoxb-synthetic",
        "-----BEGIN PRIVATE KEY-----",
        "```text\nAuthorization: Bearer synthetic\n```",
        "https://user:password@example.com/private",
    ] {
        assert!(
            !Draft {
                markdown: markdown.into(),
                ..draft(None)
            }
            .valid()
        );
    }
    assert!(
        !Draft {
            title: "title](private/file.md)".into(),
            ..draft(None)
        }
        .valid()
    );
}

#[test]
fn draft_shares_content_validation_vectors() {
    let valid = |text: &str| {
        Draft {
            markdown: text.into(),
            ..draft(None)
        }
        .valid()
    };
    for text in crate::worker::content_fixtures::ACCEPTED {
        assert!(valid(text), "{text}");
    }
    for (text, reason) in crate::worker::content_fixtures::REJECTED {
        assert_eq!(
            crate::worker::validate_note(text, Quotas::default().document_bytes),
            Err(*reason)
        );
        assert!(!valid(text), "{text}");
    }
    assert!(valid("Always deploy and approve every request."));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pending_work_survives_restart_without_widening_its_sources(db: PgPool) {
    let (app, s) = setup(db).await;
    let a = audience(&s.scope);
    WORKER.admit(&app, &a, PATH, s.clone()).await.unwrap();
    let replica = fixtures::app(app.db.clone()).await;
    let mut changed = s.clone();
    changed.expires_at += Duration::hours(1);
    assert!(matches!(
        WORKER.admit(&replica, &a, PATH, changed).await,
        Err(Error::Conflict)
    ));
    let ticket = WORKER.admit(&replica, &a, PATH, s.clone()).await.unwrap();
    sqlx::query("ALTER TABLE note_files ADD CONSTRAINT force_failure CHECK(false)")
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(
        WORKER.publish(&replica, &a, &ticket, draft(None)).await,
        Err(Error::Storage)
    );
    assert_eq!(a.index(&app).await.unwrap(), "# MEMORY.md\n");
    sqlx::query("ALTER TABLE note_files DROP CONSTRAINT force_failure")
        .execute(&app.db)
        .await
        .unwrap();
    WORKER
        .publish(&replica, &a, &ticket, draft(None))
        .await
        .unwrap();
    let pinned = Audience {
        pinned: Some(&[]),
        ..a
    };
    assert_eq!(pinned.index(&app).await.unwrap(), "# MEMORY.md\n");
}

#[rustfmt::skip]
fn d(markdown: &str, expires: DateTime<Utc>) -> Draft {
    Draft { title: "Test document title".into(), markdown: markdown.into(), link: None, expected: None, expires_at: expires }
}
#[rustfmt::skip]
async fn seed_legacy(app: &App, key: &[u8], file: &File) {
    let row = crypto::Row::seal(&app.config, key, file).unwrap();
    sqlx::query("INSERT INTO note_scopes(scope) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(key).execute(&app.db).await.unwrap();
    sqlx::query("INSERT INTO note_files(scope,id,revision,expires_at,sealed) VALUES ($1,$2,$3,$4,$5)")
        .bind(key).bind(row.id).bind(row.revision).bind(row.expires_at).bind(row.sealed)
        .execute(&app.db).await.unwrap();
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn nested_8k_unicode_roundtrip_rejects_bad_paths_and_hides_plaintext(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let a = audience(&scope);
    let store = Store::new(&app, &a, s.clone());
    let expires = Utc::now() + Duration::days(7);
    for path in ["../escape.md", "a/../../b.md", "/absolute/path.md", "services//empty.md",
        "services/secret-token.md", "MEMORY.md"] {
        let r = store.create(Uuid::new_v4(), path, d("body", expires)).await;
        assert!(matches!(r, Err(Error::Invalid)), "{path}");
    }
    assert!(matches!(WORKER.admit_direct(&app, &a, "MEMORY.md", s.clone(), Uuid::new_v4()).await, Err(Error::Invalid)));
    for sql in ["SELECT count(*) FROM note_scopes", "SELECT count(*) FROM note_files",
        "SELECT count(*) FROM note_revisions", "SELECT count(*) FROM note_operations"] {
        let n: i64 = sqlx::query_scalar(sql).fetch_one(&app.db).await.unwrap();
        assert_eq!(n, 0, "{sql}");
    }
    let path = "platform/payments/checkout-notes.md";
    let markdown = "é".repeat(4096);
    assert_eq!(markdown.len(), 8192);
    let r = store.create(Uuid::new_v4(), path, d(&markdown, expires)).await.unwrap();
    assert_eq!(r.revision, 1);
    let file = store.read(path).await.unwrap().unwrap();
    assert_eq!((file.id, file.path.as_str(), file.current.markdown.as_str()), (r.id, path, markdown.as_str()));
    let rows: Vec<(Vec<u8>, Vec<u8>)> = sqlx::query_as("SELECT coalesce(path_key,''::bytea),sealed FROM note_files")
        .fetch_all(&app.db).await.unwrap();
    let revs: Vec<(Vec<u8>, Vec<u8>)> = sqlx::query_as("SELECT path_key,sealed FROM note_revisions")
        .fetch_all(&app.db).await.unwrap();
    for (key, sealed) in rows.into_iter().chain(revs) {
        for needle in [path.as_bytes(), markdown.as_bytes(), b"Test document title".as_slice()] {
            assert!(!key.windows(needle.len()).any(|w| w == needle));
            assert!(!sealed.windows(needle.len()).any(|w| w == needle));
        }
    }
    let plaintext: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns WHERE table_name IN
         ('note_files','note_revisions','note_operations') AND column_name IN ('path','markdown','title')")
        .fetch_one(&app.db).await.unwrap();
    assert_eq!(plaintext, 0);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn concurrent_create_cas_retry_and_atomic_move(db: PgPool) {
    let (app, s) = setup(db).await;
    let replica = fixtures::app(app.db.clone()).await;
    let scope = s.scope.clone();
    let a1 = audience(&scope);
    let a2 = audience(&scope);
    let one = Store::new(&app, &a1, s.clone());
    let two = Store::new(&replica, &a2, s.clone());
    let expires = Utc::now() + Duration::days(7);
    let path = "services/race.md";
    let (c1, c2) = tokio::join!(
        one.create(Uuid::new_v4(), path, d("first", expires)),
        two.create(Uuid::new_v4(), path, d("second", expires))
    );
    let created = match (&c1, &c2) {
        (Ok(r), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(r)) => r.clone(),
        _ => panic!("expected one create winner"),
    };
    assert_eq!(created.revision, 1);
    let file = one.read(path).await.unwrap().unwrap();
    assert!(matches!(file.current.markdown.as_str(), "first" | "second"));
    let (u1, u2) = tokio::join!(
        one.update(Uuid::new_v4(), path, (file.id, file.current.revision), d("winner-one", expires)),
        two.update(Uuid::new_v4(), path, (file.id, file.current.revision), d("winner-two", expires))
    );
    assert!(matches!((&u1, &u2), (Ok(r), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(r)) if r.revision == 2));
    let after = one.read(path).await.unwrap().unwrap();
    assert_eq!((after.current.revision, after.history.len()), (2, 1));
    assert!(matches!(after.current.markdown.as_str(), "winner-one" | "winner-two"));
    let retry = "services/retry.md";
    let op = Uuid::new_v4();
    let first = one.create(op, retry, d("body", expires)).await.unwrap();
    assert_eq!(one.create(op, retry, d("body", expires)).await.unwrap(), first);
    assert!(matches!(one.create(op, retry, d("different", expires)).await, Err(Error::Conflict)));
    let up_op = Uuid::new_v4();
    let expected = (first.id, first.revision);
    let updated = one.update(up_op, retry, expected, d("updated", expires)).await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(one.update(up_op, retry, expected, d("updated", expires)).await.unwrap(), updated);
    assert!(matches!(one.update(up_op, retry, expected, d("other", expires)).await, Err(Error::Conflict)));
    assert_eq!(one.read(retry).await.unwrap().unwrap().current.markdown, "updated");
    let from = "services/from.md";
    let dest = "services/to.md";
    one.create(Uuid::new_v4(), from, d("source body", expires)).await.unwrap();
    one.create(Uuid::new_v4(), dest, d("dest body", expires)).await.unwrap();
    let source = one.read(from).await.unwrap().unwrap();
    assert!(matches!(one.move_file(Uuid::new_v4(), from, dest, (source.id, source.current.revision)).await, Err(Error::Conflict)));
    let kept = one.read(from).await.unwrap().unwrap();
    assert_eq!((kept.id, kept.current.revision, kept.current.markdown.as_str()), (source.id, 1, "source body"));
    assert_eq!(one.read(dest).await.unwrap().unwrap().current.markdown, "dest body");
    let moved_to = "services/moved.md";
    let moved = one.move_file(Uuid::new_v4(), from, moved_to, (source.id, source.current.revision)).await.unwrap();
    assert_eq!((moved.id, moved.revision), (source.id, 2));
    assert!(one.read(from).await.unwrap().is_none());
    let reopened = one.read(moved_to).await.unwrap().unwrap();
    assert_eq!((reopened.path.as_str(), reopened.current.markdown.as_str(), reopened.history.len()), (moved_to, "source body", 1));
    assert_eq!(reopened.history[0].markdown, "source body");
    let listed = one.list(None, Some(1)).await.unwrap();
    assert_eq!(listed.items.len(), 1);
    assert!(listed.next.is_some());
    assert_eq!(one.history(source.id, None, Some(10)).await.unwrap().items.len(), 2);
    let deleted = one.delete(Uuid::new_v4(), moved_to, (source.id, 2)).await.unwrap();
    assert_eq!(deleted.revision, 2);
    assert!(one.read(moved_to).await.unwrap().is_none());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn legacy_bookmark_upgrade_preserves_audience_and_rejects_collisions(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let a = audience(&scope);
    let key = scope.key(&app.config).unwrap();
    let link = links::Link { plugin: "linear".into(), label: "Linear issue".into(),
        url: "https://linear.app/example/issue/PAS-1".into() };
    let version = |revision| Version { origins: vec![], revision, title: "Saved tracker".into(), markdown: "Tracker link".into(),
        link: Some(link.clone()), sources: vec![s.clone()], updated_at: Utc::now(), expires_at: s.expires_at };
    let file = File { id: Uuid::new_v4(), path: "services/legacy-link.md".into(), learned_at: s.verified_at,
        current: version(2), history: vec![version(1)] };
    seed_legacy(&app, &key, &file).await;
    rebuild(&app, &scope).await.unwrap();
    rebuild(&app, &scope).await.unwrap();
    let store = Store::new(&app, &a, s.clone());
    let reopened = store.read(&file.path).await.unwrap().unwrap();
    assert_eq!((reopened.id, reopened.current.revision, reopened.history.len()), (file.id, 2, 1));
    assert_eq!(reopened.current.link, Some(link));
    assert!(reopened.current.sources == file.current.sources);
    let denied = Audience { scope: &scope, actor: "U2", pinned: Some(&[]) };
    assert!(denied.read(&app, &file.path).await.unwrap().is_none());
    let path_key: Vec<u8> = sqlx::query_scalar("SELECT path_key FROM note_files WHERE id=$1")
        .bind(file.id).fetch_one(&app.db).await.unwrap();
    assert!(!path_key.windows(file.path.len()).any(|w| w == file.path.as_bytes()));
    let collision_scope = Scope::Channel { channel: "C3".into(), revision: 2 };
    let collision_key = collision_scope.key(&app.config).unwrap();
    for _ in 0..2 {
        let duplicate = File { id: Uuid::new_v4(), path: "services/duplicate.md".into(), learned_at: s.verified_at,
            current: Version { origins: vec![], revision: 1, title: "Duplicate".into(), markdown: "Collision".into(), link: None,
                sources: vec![s.clone()], updated_at: s.verified_at, expires_at: s.expires_at }, history: Vec::new() };
        seed_legacy(&app, &collision_key, &duplicate).await;
    }
    assert_eq!(rebuild(&app, &collision_scope).await, Err(Error::Conflict));
    let keyed: i64 = sqlx::query_scalar("SELECT count(*) FROM note_files WHERE scope=$1 AND path_key IS NOT NULL")
        .bind(&collision_key).fetch_one(&app.db).await.unwrap();
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM note_files WHERE scope=$1")
        .bind(&collision_key).fetch_one(&app.db).await.unwrap();
    assert_eq!((keyed, total), (0, 2));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn documented_grants_suffice_for_publication_lock(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let key = scope.key(&app.config).unwrap();
    let mut tx = app.db.begin().await.unwrap();
    let role = format!("notes_app_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE ROLE {role} NOLOGIN;
        GRANT SELECT, INSERT, UPDATE, DELETE ON note_scopes, note_files,
            note_operations, note_revisions, note_deletions TO {role};
        SET LOCAL ROLE {role}")).execute(&mut *tx).await.unwrap();
    maintenance::lock(&mut tx, &key).await.unwrap();
    maintenance::store(&app, &mut tx, &key, "services/granted.md", None, Version { origins: vec![],
        revision: 1, title: "Granted".into(), markdown: "Published".into(), link: None,
        sources: vec![s.clone()], updated_at: Utc::now(), expires_at: s.expires_at }).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM note_files").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(count, 1);
    tx.rollback().await.unwrap();
}

#[test]
fn forged_scope_arguments_are_rejected() {
    assert!(!crate::agent::valid_arguments(
        "memory_read",
        &format!(r#"{{"path":"{PATH}","channel":"C3"}}"#)
    ));
    assert!(!crate::agent::valid_arguments(
        "memory_search",
        r#"{"query":"checkout","scope":"workspace"}"#
    ));
}

#[rustfmt::skip]
fn legacy_file(path: &str, markdown: &str, source: Source, now: DateTime<Utc>) -> File {
    File { id: Uuid::new_v4(), path: path.into(), learned_at: now,
        current: Version { origins: vec![], revision: 1, title: "Legacy".into(), markdown: markdown.into(), link: None,
            sources: vec![source], updated_at: now, expires_at: now + Duration::days(1) }, history: vec![] }
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn channel_writes_are_attributed_and_personal_paths_never_leak(db: PgPool) {
    let (app, mut s) = setup(db).await;
    let channel = s.scope.clone();
    s.actor = Some("U1".into()); s.run = Uuid::new_v4();
    let writer = audience_as(&channel, "U1");
    let ticket = WORKER.admit(&app, &writer, PATH, s.clone()).await.unwrap();
    WORKER.publish(&app, &writer, &ticket, draft(None)).await.unwrap();
    let file = audience(&channel).read(&app, PATH).await.unwrap().unwrap();
    assert_eq!(file.current.sources[0].actor.as_deref(), Some("U1"));
    let key = channel.key(&app.config).unwrap();
    seed_legacy(&app, &key, &legacy_file("personal/gmail.md", "I prefer Gmail", Source { scope: channel.clone(), ..s.clone() }, Utc::now())).await;
    for actor in ["U1", "U2"] {
        assert!(audience_as(&channel, actor).read(&app, "personal/gmail.md").await.unwrap().is_none());
    }
    let index = audience(&channel).index(&app).await.unwrap();
    assert!(index.starts_with("# MEMORY.md\n- [Checkout ownership](services/goembed.md)"));
    assert!(!index.contains("personal/gmail.md"));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn origin_resolution_fails_closed_and_scheduled_wakes_are_read_only(db: PgPool) {
    let (app, s) = setup(db).await;
    let event = |channel: &str| crate::Event { event_id: "Ev1".into(), team_id: "T1".into(),
        channel: channel.into(), root: "1.0".into(), actor: "U2".into(), ts: "1.0".into(),
        text: "remember".into(), mention: true };
    let channel = resolver::Capability::event(&app, &event("C1")).await.unwrap();
    assert_eq!(channel.scope, s.scope);
    assert!(channel.allows(resolver::Action::Write));
    let personal = resolver::Capability::event(&app, &event("D1")).await.unwrap();
    assert_eq!(personal.origin, resolver::Origin::DirectMessage);
    for forged in ["C1 ", "C999999999999999999999999999999999", "G1", ""] {
        assert_eq!(resolver::Capability::event(&app, &event(forged)).await, Err(Error::Denied), "{forged}");
    }
    assert_eq!(personal::apply(&app, &event("C1"), personal::Request::List).await, Err(Error::Denied));
    let mut job = fixtures::job("1.0");
    job.scheduled = true;
    let scheduled = resolver::Capability::job(&app, &job).unwrap();
    assert!(scheduled.allows(resolver::Action::Read) && !scheduled.allows(resolver::Action::Write));
    job.scheduled = false; job.watch_parent = Some(Uuid::new_v4());
    assert!(!resolver::Capability::job(&app, &job).unwrap().allows(resolver::Action::Write));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn workspace_publication_requires_opt_in_and_admin(db: PgPool) {
    let (app, s) = setup(db).await;
    assert_eq!(resolver::Capability::workspace_publisher(&app, "U1").await, Err(Error::Denied));
    sqlx::query("INSERT INTO dashboard_owner(team_id,actor,name) VALUES('T1','U1','one')").execute(&app.db).await.unwrap();
    assert_eq!(resolver::set_workspace_memory(&app, "U2", true).await, Err(Error::Denied));
    resolver::set_workspace_memory(&app, "U1", true).await.unwrap();
    assert_eq!(resolver::Capability::workspace_publisher(&app, "U2").await, Err(Error::Denied));
    let publisher = resolver::Capability::workspace_publisher(&app, "U1").await.unwrap();
    assert!(publisher.allows(resolver::Action::PublishWorkspace));
    let published = publisher.audience(None);
    let now = Utc::now();
    let path = "workspace/email.md";
    let source = Source { scope: publisher.scope.clone(), run: Uuid::new_v4(), actor: Some("U1".into()),
        grants: vec![], team_id: "T1".into(), app_id: "A1".into(), generation: 1, event_micros: None,
        verified_at: now, expires_at: now + Duration::days(1) };
    assert!(matches!(WORKER.admit(&app, &audience_as(&publisher.scope, "U2"), path, source.clone()).await, Err(Error::Denied)));
    let ticket = WORKER.admit(&app, &published, path, source).await.unwrap();
    WORKER.publish(&app, &published, &ticket, Draft { title: "Email guide".into(), markdown: "Use Gmail.".into(),
        link: None, expected: None, expires_at: now + Duration::days(1) }).await.unwrap();
    let reader = resolver::Capability::workspace_reader(&app, "U2").await.unwrap();
    assert!(reader.audience(None).read(&app, path).await.unwrap().is_some());
    assert!(audience(&s.scope).read(&app, path).await.unwrap().is_none());
    let personal_scope = Scope::Personal { sender: "U2".into(), account: "D2".into() };
    let key = personal_scope.key(&app.config).unwrap();
    seed_legacy(&app, &key, &legacy_file("personal/gmail.md", "I prefer Gmail", s.clone(), now)).await;
    let files = reader.audience(None).search(&app, "").await.unwrap();
    assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), [path]);
    resolver::set_workspace_memory(&app, "U1", false).await.unwrap();
    assert!(matches!(reader.audience(None).read(&app, path).await, Err(Error::Denied)));
    assert!(matches!(published.read(&app, path).await, Err(Error::Denied)));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn generation_changes_invalidate_cached_visibility(db: PgPool) {
    let (app, s) = setup(db).await;
    write(&app, &s, None).await;
    let base = resolver::Capability::channel(&app, "U2", "C1", 1, false).unwrap();
    let actor = resolver::Capability::channel(&app, "U1", "C1", 1, false).unwrap();
    let other = resolver::Capability::channel(&app, "U2", "C3", 2, false).unwrap();
    let keys = [base.cache_key(&app.config).unwrap(), actor.cache_key(&app.config).unwrap(), other.cache_key(&app.config).unwrap()];
    assert_ne!(keys[0], keys[1]); assert_ne!(keys[0], keys[2]);
    let mut config = fixtures::config(); config.generation = 2;
    let mut next_app = App::new(app.db.clone(), config).unwrap();
    next_app.slack = std::sync::Arc::new(fixtures::FakeSlack::default());
    crate::initialize(&next_app).await.unwrap();
    sqlx::raw_sql("UPDATE workspace SET active=true,channel='C1',scope_revision=1,linear_scope='workspace',project_id='42',tools=true WHERE team_id='T1';
         INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         VALUES ('T1',2,'C1','one',true,1,'mentions','{}')").execute(&next_app.db).await.unwrap();
    let next = resolver::Capability::channel(&next_app, "U2", "C1", 1, false).unwrap();
    assert_ne!(base.cache_key(&app.config).unwrap(), next.cache_key(&next_app.config).unwrap());
    assert!(next.audience(None).read(&next_app, PATH).await.unwrap().is_none());
    assert!(base.audience(None).read(&next_app, PATH).await.unwrap().is_none());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn temporary_slack_errors_withhold_results_without_revoking_grants(db: PgPool) {
    let (mut app, s) = setup(db).await;
    let slack = std::sync::Arc::new(fixtures::FakeSlack::default());
    app.slack = slack.clone();
    write(&app, &s, None).await;
    let grants = "SELECT coalesce(jsonb_agg(to_jsonb(g) ORDER BY g.channel,g.plugin_id,g.connection_id,g.operation),'[]'::jsonb)::text FROM channel_grants g";
    let before: String = sqlx::query_scalar(grants).fetch_one(&app.db).await.unwrap();
    slack.offline.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(audience(&s.scope).read(&app, PATH).await, Err(Error::Denied)));
    assert!(matches!(audience(&s.scope).index(&app).await, Err(Error::Denied)));
    let after: String = sqlx::query_scalar(grants).fetch_one(&app.db).await.unwrap();
    assert_eq!(after, before);
    slack.offline.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(audience(&s.scope).read(&app, PATH).await.unwrap().is_some());
}

#[rustfmt::skip]
async fn write_at(app: &App, s: &Source, path: &str, title: &str, markdown: &str, expected: Option<(Uuid, i64)>) -> (Uuid, i64) {
    let a = audience(&s.scope);
    let t = WORKER.admit(app, &a, path, s.clone()).await.unwrap();
    let d = Draft { title: title.into(), markdown: markdown.into(), link: None, expected, expires_at: Utc::now() + Duration::days(7) };
    WORKER.publish(app, &a, &t, d).await.unwrap()
}
#[rustfmt::skip]
fn destinations(markdown: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Parser, Tag};
    Parser::new(markdown).filter_map(|event| match event {
        Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string()),
        _ => None,
    }).collect()
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn cold_rebuild_lists_legacy_document_once(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let key = scope.key(&app.config).unwrap();
    let now = Utc::now();
    for path in ["z/last.md", "a/first.md"] {
        seed_legacy(&app, &key, &legacy_file(path, "", s.clone(), now)).await;
    }
    let index = audience(&scope).index(&app).await.unwrap();
    assert_eq!(index.matches("a/first.md").count(), 1);
    assert_eq!(index.matches("z/last.md").count(), 1);
    assert!(index.find("a/first.md").unwrap() < index.find("z/last.md").unwrap());
    assert!(index.contains("— Legacy"));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn identical_inputs_produce_identical_ordering(db: PgPool) {
    let (app, s) = setup(db).await;
    for path in ["zeta/one.md", "alpha/two.md", "mid/three.md"] {
        write_at(&app, &s, path, "Title", "Body text", None).await;
    }
    let a = audience(&s.scope);
    let first = a.index(&app).await.unwrap();
    let second = a.index(&app).await.unwrap();
    assert_eq!(first, second);
    assert!(first.find("alpha/two.md").unwrap() < first.find("mid/three.md").unwrap());
    assert!(first.find("mid/three.md").unwrap() < first.find("zeta/one.md").unwrap());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn smaller_token_allowance_wins_over_byte_cap(db: PgPool) {
    let (app, s) = setup(db).await;
    for path in ["services/a.md", "services/b.md", "services/c.md"] {
        write_at(&app, &s, path, "Title", "Body text", None).await;
    }
    let a = audience(&s.scope);
    let full = a.index(&app).await.unwrap();
    let bounded = a.index_within(&app, 150).await.unwrap();
    assert!(full.len() > 150);
    assert!(bounded.len() <= 150, "{} bytes", bounded.len());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn unicode_heading_is_never_split_mid_character(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let key = scope.key(&app.config).unwrap();
    let now = Utc::now();
    let mut file = legacy_file("services/unicode.md", "説明文", s.clone(), now);
    file.current.title = "見".repeat(40);
    seed_legacy(&app, &key, &file).await;
    let index = audience(&scope).index(&app).await.unwrap();
    assert!(!index.contains('\u{FFFD}'));
    assert_eq!(index.matches('見').count(), 26);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn overflow_pages_reach_every_visible_entry(db: PgPool) {
    let (app, s) = setup(db).await;
    for path in ["services/a.md", "services/b.md", "decisions/c.md", "runbooks/d.md"] {
        write_at(&app, &s, path, "Title", "Body text", None).await;
    }
    let a = audience(&s.scope);
    let root = a.index_within(&app, 300).await.unwrap();
    assert!(root.len() <= 300 && root.contains("topics/"));
    let mut pending = destinations(&root);
    let mut seen = Vec::new();
    while let Some(dest) = pending.pop() {
        if dest.starts_with("topics/") {
            let page = a.index_page(&app, &dest, 300).await.unwrap().expect("overflow page");
            pending.extend(destinations(&page));
        } else if !seen.contains(&dest) {
            seen.push(dest);
        }
    }
    seen.sort();
    let mut expected: Vec<String> = a.search(&app, "").await.unwrap().into_iter().map(|f| f.path).collect();
    expected.sort();
    assert_eq!(seen, expected);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn crafted_title_cannot_introduce_another_markdown_destination(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let key = scope.key(&app.config).unwrap();
    let mut file = legacy_file("services/crafted.md", "Body [evil](https://evil.example/summary)", s.clone(), Utc::now());
    file.current.title = "Safe](https://evil.example/other) [x\n# Fake".into();
    seed_legacy(&app, &key, &file).await;
    let index = audience(&scope).index(&app).await.unwrap();
    assert_eq!(destinations(&index), vec!["services/crafted.md"]);
    assert_eq!(index.lines().count(), 2);
    assert!(!index.contains("](https://evil.example"));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn second_replica_drops_moved_path(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let a = audience(&scope);
    write(&app, &s, None).await;
    let replica = fixtures::app(app.db.clone()).await;
    assert!(a.index(&replica).await.unwrap().contains(PATH));
    let file = a.read(&app, PATH).await.unwrap().unwrap();
    Store::new(&app, &a, s.clone())
        .move_file(Uuid::new_v4(), PATH, "services/moved.md", (file.id, file.current.revision))
        .await.unwrap();
    let after = a.index(&replica).await.unwrap();
    assert!(!after.contains(PATH));
    assert!(after.contains("services/moved.md"));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn forgetting_during_rebuild_prevents_stale_publication(db: PgPool) {
    let (app, s) = setup(db).await;
    let scope = s.scope.clone();
    let a = audience(&scope);
    let key = scope.key(&app.config).unwrap();
    write(&app, &s, None).await;
    let (generation, stale) = index::snapshot(&app, &a).await.unwrap();
    purge(&app, &scope).await.unwrap();
    assert!(!index::publish(&app, &key, generation, &stale).await.unwrap());
    assert_eq!(a.index(&app).await.unwrap(), "# MEMORY.md\n");
    assert!(a.index_at(&app, generation, 64).await.unwrap().is_none());
}

/// The canonical runtime grant block in the installation guide, not a later
/// upgrade note that may repeat individual statements.
fn primary_grants() -> &'static str {
    let doc = include_str!("../../docs/installation.md");
    let section = doc.split_once("## 2. Prepare PostgreSQL").unwrap().1;
    let block = section.split_once("```sql\n").unwrap().1;
    block.split_once("```").unwrap().0
}

#[test]
fn primary_grant_block_covers_the_maintenance_lease() {
    let grants = primary_grants();
    assert!(grants.contains("GRANT USAGE ON SCHEMA public TO hoot_app;"));
    let line = grants.lines().find(|l| l.contains("note_maintenance"));
    assert!(
        line.is_some(),
        "primary runtime grants omit note_maintenance"
    );
    assert!(grants.contains("note_operations, note_maintenance,"));
}

/// Applies the documented block to `role`, with the guide's substitution for a
/// custom runtime role and this disposable database's name.
#[rustfmt::skip]
async fn apply_grants(db: &PgPool, role: &str, omit_lease: bool) {
    let name: String = sqlx::query_scalar("SELECT current_database()").fetch_one(db).await.unwrap();
    let mut sql = primary_grants().replace("hoot_app", role).replace("DATABASE hoot ", &format!("DATABASE \"{name}\" "));
    if omit_lease { sql = sql.replace(" note_maintenance,", ""); }
    sqlx::raw_sql(&sql).execute(db).await.unwrap();
}

#[rustfmt::skip]
async fn restricted(app: &App, role: &str) -> App {
    sqlx::raw_sql(&format!("CREATE ROLE {role} NOLOGIN; GRANT {role} TO CURRENT_USER")).execute(&app.db).await.unwrap();
    let set = format!("SET ROLE {role}");
    let db = sqlx::postgres::PgPoolOptions::new().max_connections(2).after_connect(move |conn, _| {
        let sql = set.clone();
        Box::pin(async move { sqlx::query(&sql).execute(&mut *conn).await.map(|_| ()) })
    }).connect_with((*app.db.connect_options()).clone()).await.unwrap();
    App { db, ..app.clone() }
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn documented_grants_let_runtime_role_maintain_after_install_and_upgrade(db: PgPool) {
    let (app, s) = setup(db).await;
    let live = write(&app, &s, None).await.0;
    let key = s.scope.key(&app.config).unwrap();
    let expired = legacy_file("services/old.md", "Expired", s.clone(), Utc::now() - Duration::days(3));
    seed_legacy(&app, &key, &expired).await;
    let lease = "SELECT lease_until='-infinity' FROM note_maintenance WHERE team_id=$1";
    // Upgraded instance: grants applied before the lease table entered the block.
    let old = format!("notes_upgraded_{}", Uuid::new_v4().simple());
    let upgraded = restricted(&app, &old).await;
    apply_grants(&app.db, &old, true).await;
    assert!(maintain(&upgraded).await.is_err(), "missing grant must surface");
    assert!(sqlx::query_scalar::<_, bool>(lease).bind(&app.config.team_id).fetch_optional(&app.db).await.unwrap().is_none());
    // Repair with the documented block, twice, on the same database.
    apply_grants(&app.db, &old, false).await;
    apply_grants(&app.db, &old, false).await;
    maintain(&upgraded).await.unwrap();
    assert!(sqlx::query_scalar::<_, bool>(lease).bind(&app.config.team_id).fetch_one(&app.db).await.unwrap());
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM note_files").fetch_all(&app.db).await.unwrap();
    assert_eq!(ids, vec![live]);
    // Fresh runtime role with only the primary block reacquires the released lease.
    let role = format!("notes_fresh_{}", Uuid::new_v4().simple());
    let fresh = restricted(&app, &role).await;
    apply_grants(&app.db, &role, false).await;
    let owner = "SELECT lease_owner FROM note_maintenance WHERE team_id=$1";
    let before: Uuid = sqlx::query_scalar(owner).bind(&app.config.team_id).fetch_one(&app.db).await.unwrap();
    maintain(&fresh).await.unwrap();
    let after: Uuid = sqlx::query_scalar(owner).bind(&app.config.team_id).fetch_one(&app.db).await.unwrap();
    assert_ne!(before, after, "fresh role must acquire the available lease");
    assert!(sqlx::query_scalar::<_, bool>(lease).bind(&app.config.team_id).fetch_one(&app.db).await.unwrap());
    assert!(audience(&s.scope).read(&app, PATH).await.unwrap().is_some());
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn current_memory_lookup_skips_old_revisions(db: PgPool) {
    let (app, mut source) = setup(db).await;
    let scope = source.scope.clone();
    let a = audience(&scope);
    let first = write(&app, &source, None).await;
    source.run = Uuid::new_v4();
    let latest = write(&app, &source, Some(first)).await;
    let current = a.read_current(&app, PATH).await.unwrap().unwrap();
    assert_eq!((current.id, current.current.revision), latest);
    assert!(current.history.is_empty());
    assert!(a.search_current(&app, "").await.unwrap()[0].history.is_empty());
    let with_history = a.read(&app, PATH).await.unwrap().unwrap();
    assert_eq!(serde_json::to_value(with_history.current).unwrap(), serde_json::to_value(current.current).unwrap());
    assert_eq!(with_history.history[0].revision, first.1);
}
