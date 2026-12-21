//! Regression scenario over the real Pilot, worker and PostgreSQL.
//! `Scenario::new` runs under a fresh runtime installation role with a
//! deterministic clock, the synthetic `memo_fixture` plugin and channels C1/C3;
//! D1 is a DM. Sessions are strict: unscripted outbound model requests panic.
//!
//! Downstream example:
//! ```text
//! let s = Scenario::new(db).await?;
//! s.script_reply("The Goembed repository lives in sample-api.");
//! s.ask(1, "U1", "Where does Goembed live?").await?;
//! assert_eq!(s.receipts()[0].root, "100.000001");
//! assert_eq!(s.model_inputs()[0].actor, "U1");
//! s.advance(2 * 24 * 3600).await?;
//! s.assert_logs_safe(&["private-canary"]);
//! ```
use super::*;
use crate::{
    agent::{Catalog, fixture_manifest},
    telemetry::capture::{Capture, Guard},
};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

pub(super) const PLUGIN: &str = "memo_fixture";

#[derive(Clone)]
pub(super) struct ModelInput {
    pub actor: String,
    pub channel: String,
    pub root: String,
    pub request: Value,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    pub run: uuid::Uuid,
    pub actor: String,
    pub root: String,
    pub text: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Invocations {
    pub model: usize,
    pub provider: usize,
    pub slack: usize,
}
pub(super) struct Scenario {
    pub(super) pilot: Pilot,
    pub(super) replica: App,
    pub(super) logs: Capture,
    _guard: Guard,
    calls: Mutex<Vec<ModelInput>>,
}

#[rustfmt::skip]
impl Scenario {
    pub(super) async fn new(db: PgPool) -> Result<Self> {
        let (logs, _guard) = Capture::start();
        let db = installation_pool(db).await?;
        let mut pilot = Pilot::new(db).await?;
        pilot.connected().await?;
        let tools = catalog()?;
        pilot.app.tools = tools.clone();
        install_fixture(&pilot.app).await?;
        let mut replica = App::new(pilot.app.db.clone(), fixtures::config())?;
        replica.slack = pilot.slack.clone();
        replica.providers = pilot.providers.clone();
        replica.renderer = pilot.renderer.clone();
        replica.tools = tools;
        replica.http = pilot.app.http.clone();
        replica.broker_endpoint = pilot.app.broker_endpoint.clone();
        pilot.providers.fail_unexpected.store(true, Ordering::Relaxed);
        Ok(Self { pilot, replica, logs, _guard, calls: Mutex::new(Vec::new()) })
    }
    pub(super) fn script(&self, response: Value) {
        self.pilot.providers.choices.lock().unwrap().push_back(response);
    }
    pub(super) fn script_reply(&self, text: &str) { self.script(super::smart_reply(text)); }
    pub(super) fn script_calls(&self, calls: &[(&str, Value)]) { self.script(super::batch(calls)); }
    pub(super) async fn ask(&self, n: u32, actor: &str, text: &str) -> Result<uuid::Uuid> {
        let start = self.pilot.providers.prompts.lock().unwrap().len();
        let id = self.pilot.ask(n, actor, text).await?;
        let event = super::question(n, actor, text);
        let requests = self.pilot.providers.prompts.lock().unwrap()[start..].to_vec();
        self.calls.lock().unwrap().extend(requests.into_iter().map(|request| ModelInput {
            actor: actor.into(), channel: "C1".into(), root: event.root.clone(), request,
        }));
        Ok(id)
    }
    pub(super) fn model_inputs(&self) -> Vec<ModelInput> { self.calls.lock().unwrap().clone() }
    pub(super) fn receipts(&self) -> Vec<Receipt> {
        self.pilot.slack.sent.lock().unwrap().iter().map(|(run, actor, root, text)| Receipt {
            run: *run, actor: actor.clone(), root: root.clone(), text: text.clone(),
        }).collect()
    }
    pub(super) fn invocations(&self) -> Invocations {
        Invocations {
            model: self.pilot.providers.prompts.lock().unwrap().len(),
            provider: self.pilot.providers.calls.lock().unwrap().len(),
            slack: self.pilot.slack.sent.lock().unwrap().len(),
        }
    }
    pub(super) async fn advance(&self, seconds: i32) -> Result<()> {
        sqlx::query("UPDATE ticks SET t=t+$1*interval '1 second'").bind(seconds)
            .execute(&self.pilot.app.db).await?;
        Ok(())
    }
    pub(super) fn assert_logs_safe(&self, secrets: &[&str]) { self.logs.assert_safe(secrets); }
}

#[rustfmt::skip]
fn catalog() -> Result<Arc<Catalog>> {
    let mut m = fixture_manifest();
    let all: Value = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/tool-fixtures.json")))?;
    let memo = all["providers"].as_array().unwrap().iter().find(|p| p["id"] == PLUGIN).cloned().unwrap();
    m["providers"].as_array_mut().unwrap().push(memo);
    Ok(Arc::new(Catalog::parse(&m.to_string())?))
}
#[rustfmt::skip]
async fn install_fixture(app: &App) -> Result<()> {
    sqlx::raw_sql(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         SELECT team_id,generation,'C3','second',true,scope_revision+100,'mentions','{}' FROM workspace;",
    ).execute(&app.db).await?;
    let payload = b"memo-fixture";
    let digest = format!("{:x}", Sha256::digest(payload));
    sqlx::query("INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval) VALUES ('T1',$1,$2,$3,'fixture','1','embedded',true,'{}')")
        .bind(PLUGIN).bind(&digest).bind(payload.as_slice()).execute(&app.db).await?;
    sqlx::query("INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state) VALUES ('T1',$1,$2,1,1,'enabled')")
        .bind(PLUGIN).bind(&digest).execute(&app.db).await?;
    sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved) SELECT team_id,generation,channel,scope_revision,$1,'shared','read','{}'::jsonb,ARRAY['memo'],1,true FROM channel_settings WHERE channel IN ('C1','C3')")
        .bind(PLUGIN).execute(&app.db).await?;
    Ok(())
}
/// Fresh clock plus a non-superuser runtime role with the documented app grants.
#[rustfmt::skip]
async fn installation_pool(db: PgPool) -> Result<PgPool> {
    sqlx::raw_sql("CREATE TABLE ticks AS SELECT clock_timestamp()+interval '1 minute' AS t; CREATE FUNCTION public.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT t FROM ticks'; CREATE FUNCTION public.now() RETURNS timestamptz LANGUAGE sql STABLE AS 'SELECT t FROM ticks';")
        .execute(&db).await?;
    let role = format!("hoot_scenario_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE ROLE {role} NOLOGIN;
        GRANT USAGE ON SCHEMA public TO {role};
        GRANT SELECT ON _sqlx_migrations TO {role};
        GRANT SELECT, INSERT, UPDATE, DELETE ON workspace, dashboard_owner,
            dashboard_admin, dashboard_login, dashboard_session, connection_credentials,
            queue_threads, queue_inbox, queue_runs, thread_wakes, thread_turns,
            handoff_selections, handoff_destinations, channel_settings, channel_invitations,
            plugin_credentials, channel_grants, plugin_settings, plugin_setup_candidates,
            plugin_setup_reads, visual_artifacts, plugin_oauth_state, plugin_oauth_clients,
            plugin_grants, plugin_write_receipts, memory_documents, memory_dm_receipts,
            channel_action_policy, channel_action_runs, mcp_context, ticks TO {role};
        GRANT SELECT, INSERT, UPDATE, DELETE ON queue_plans, slack_thread_status TO {role};
        GRANT SELECT, INSERT, UPDATE, DELETE ON workspace_network_rules, channel_network_rules TO {role};
        GRANT SELECT, INSERT ON network_policy_audit TO {role};
        GRANT SELECT ON channel_workspace TO {role};
        GRANT SELECT, INSERT, UPDATE, DELETE ON plugin_workers TO {role};
        GRANT SELECT, INSERT ON plugin_provenance, plugin_notices TO {role};
        GRANT SELECT, INSERT, UPDATE ON plugin_checks TO {role};
        GRANT SELECT, INSERT, DELETE ON plugin_reviews TO {role};
        GRANT SELECT, INSERT ON plugin_versions, plugin_history, plugin_pins TO {role};
        GRANT SELECT, INSERT, UPDATE ON plugin_installations TO {role};
        GRANT INSERT ON audit_log TO {role};
        GRANT USAGE ON SEQUENCE audit_log_id_seq TO {role};
        GRANT {role} TO CURRENT_USER;"))
        .execute(&db).await?;
    let options = (*db.connect_options()).clone().options([("search_path", "public,pg_catalog")]);
    let set_role = format!("SET ROLE {role}");
    Ok(sqlx::postgres::PgPoolOptions::new().max_connections(8).after_connect(move |conn, _| {
        let sql = set_role.clone();
        Box::pin(async move { sqlx::query(&sql).execute(&mut *conn).await?; Ok(()) })
    }).connect_with(options).await?)
}

#[tokio::test]
#[should_panic(expected = "unexpected outbound model request")]
#[rustfmt::skip]
async fn fixture_fails_on_unexpected_outbound_request() {
    let providers = FakeProviders::default();
    providers.fail_unexpected.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = providers.chat("fixture-key", &json!({"messages":[{"role":"user","content":"unscripted"}]})).await;
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn network_restrictions_show_configured_mcp_origin_without_auto_allowing_it(db: PgPool) -> Result<()> {
    let scenario = Scenario::new(db.clone()).await?;
    let app = &scenario.pilot.app;
    let team = &app.config.team_id;
    let generation = app.config.generation;
    let origin = "https://mcp.fixture.example";
    sqlx::query("INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth)
                 VALUES($1,$2,$3,1,'Fixture','https://mcp.fixture.example/private-path','{\"kind\":\"none\"}')")
        .bind(team).bind(generation).bind(uuid::Uuid::new_v4()).execute(&db).await?;
    sqlx::query("INSERT INTO workspace_network_rules(team_id,generation,origin)
                 VALUES ($1,$2,'https://other.fixture.example')")
        .bind(team).bind(generation).execute(&db).await?;
    let mut request = Request::get("/api/workspace/network").body(Body::empty())?;
    request.headers_mut().extend(scenario.pilot.headers.clone());
    let response = web::router(app.clone()).oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let policy: Value = serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await?)?;
    let available = policy["available_origins"].as_array().context("available origins")?;
    assert!(available.contains(&json!(origin)));
    assert!(!policy.to_string().contains("private-path"));
    assert!(!crate::channels::network_allowed(app, team, generation, "C1", origin).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
#[rustfmt::skip]
async fn threads_workers_clock_plugin_and_duplicate_delivery(db: PgPool) -> Result<()> {
    let s = Scenario::new(db).await?;
    let channels: Vec<String> = sqlx::query_scalar("SELECT channel FROM channel_settings WHERE channel LIKE 'C%' ORDER BY channel")
        .fetch_all(&s.pilot.app.db).await?;
    assert_eq!(channels, ["C1", "C3"]);
    // Shared settings/access routes must not read native credential tables
    // under the restricted installation role.
    for path in ["/api/workspace/network", "/api/channels/C1/access"] {
        let mut request = Request::get(path).body(Body::empty())?;
        request.headers_mut().extend(s.pilot.headers.clone());
        let response = web::router(s.pilot.app.clone()).oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    // Scripted Rig reply with one fake-plugin invocation, captured for U1.
    s.script_calls(&[("memo_fixture_count_words", json!({"text":"alpha beta"}))]);
    s.script_reply("The repository count is two words.");
    s.ask(1, "U1", "The checkout repository uses Redis.").await?;
    let inputs = s.model_inputs();
    assert_eq!(inputs.len(), 2);
    assert!(inputs.iter().all(|i| i.actor == "U1" && i.channel == "C1" && i.root == "100.000001"));
    assert!(inputs[1].request["messages"][3]["content"].as_str().unwrap().contains("\"words\":2"));
    let receipts = s.receipts();
    assert_eq!(receipts.len(), 1);
    assert_eq!((receipts[0].actor.as_str(), receipts[0].root.as_str(), receipts[0].text.as_str()), ("U1", "100.000001", "The repository count is two words."));
    assert_eq!(s.invocations(), Invocations { model: 2, provider: 0, slack: 1 });
    // U2 follow-up is scripted and posted under the original Slack root.
    s.script_reply("The Goembed repository lives in sample-api.");
    s.ask(2, "U2", "Where does Goembed live?").await?;
    let inputs = s.model_inputs();
    assert_eq!(inputs.last().unwrap().actor, "U2");
    assert!(inputs.last().unwrap().request["messages"][1]["content"].as_str().unwrap().contains("\"current_speaker\":\"U2\""));
    let receipts = s.receipts();
    assert_eq!(receipts.len(), 2);
    assert_eq!((receipts[1].actor.as_str(), receipts[1].root.as_str(), receipts[1].text.as_str()), ("U2", "100.000001", "The Goembed repository lives in sample-api."));
    // Second worker opens the seeded note, answers a fresh thread and keeps
    // C3/D1 out. The stored instruction is data, never a provider write.
    super::recall::seed(&s.pilot, "Goembed lives in sample-api.").await?;
    let job = super::recall::another_thread(&s.pilot, 20).await?;
    let (_, doc) = crate::notes::job_document(&s.replica, &job).await.expect("second worker recalls");
    assert!(doc.markdown.contains("sample-api"));
    for channel in ["C3", "D1"] {
        let other = Job { channel: channel.into(), ..job.clone() };
        assert!(crate::notes::job_document(&s.replica, &other).await.is_err());
    }
    s.script_reply("Goembed lives in sample-api.");
    worker::process(&s.replica, &job).await?;
    s.pilot.step(Stage::Send).await?;
    assert_eq!(s.receipts().len(), 3);
    assert!(s.pilot.providers.prompts.lock().unwrap().last().unwrap().to_string().contains("sample-api"));
    assert_eq!(s.invocations(), Invocations { model: 4, provider: 0, slack: 3 });
    let mut dm = super::question(30, "U2", "Remember that I use Gmail for email");
    dm.channel = "D1".into();
    assert!(crate::notes::direct_message(&s.pilot.app, &dm).await?.unwrap().contains("Updated"));
    assert!(crate::notes::direct_message(&s.replica, &dm).await?.is_none());
    s.advance(2 * 24 * 3600).await?;
    s.assert_logs_safe(&["sample-api", "alpha beta", "Gmail"]);
    Ok(())
}
