//! Opt-in product evaluations. Drive the same queue, worker, policy and memory
//! storage as the offline pilot, but let a real free model choose every action.
//! No provider credentials are put in the fixture database.

use super::*;
use crate::{diag, notes::Scope, providers::Client};
use anyhow::{Context, bail, ensure};
use std::{
    sync::{Mutex, atomic::AtomicUsize},
    time::Instant,
};
use zeroize::Zeroizing;

mod flows;

const MAX_CALLS: usize = 36;

struct LiveModel {
    client: Client,
    key: Zeroizing<String>,
    model: Model,
    budget: ModelBudget,
    calls: AtomicUsize,
    fixture: Arc<FakeProviders>,
    pace: tokio::sync::Mutex<Option<Instant>>,
    successful: AtomicUsize,
    trace: Mutex<Vec<Value>>,
    prompts: Mutex<Vec<Value>>,
    failures: Mutex<Vec<&'static str>>,
}

fn free_model_id(id: &str) -> bool {
    id.ends_with(":free")
        && crate::providers::openrouter::valid_model(id)
        && !id.starts_with("openrouter/")
        && !id.starts_with('~')
}

fn free_request(request: &Value, model: &str) -> Result<Value> {
    ensure!(free_model_id(model), "eval requires a pinned :free model");
    ensure!(request["model"] == model, "unexpected model in eval");
    ensure!(
        request["models"].is_null() && request["route"].is_null(),
        "model fallback refused"
    );
    let mut body = request.clone();
    // Use the real Hoot request; narrow its route, never expand it.
    ensure!(body["provider"].is_object(), "missing provider safeguards");
    body["provider"]["allow_fallbacks"] = json!(false);
    body["provider"]["require_parameters"] = json!(true);
    body["provider"]["data_collection"] = json!("deny");
    body["provider"]["max_price"] = json!({
        "prompt":"0", "completion":"0", "request":"0"
    });
    Ok(body)
}

impl LiveModel {
    async fn new() -> Result<Self> {
        let model_id = std::env::var("HOOT_EVAL_MODEL").context("set HOOT_EVAL_MODEL")?;
        ensure!(
            free_model_id(&model_id),
            "eval requires a pinned :free model"
        );
        let key = Zeroizing::new(
            std::env::var("HOOT_EVAL_OPENROUTER_KEY").context("set HOOT_EVAL_OPENROUTER_KEY")?,
        );
        ensure!(!key.trim().is_empty(), "missing dedicated eval key");
        let http = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()?;
        let client = crate::providers::new(http);
        let model = client
            .models(&key)
            .await?
            .into_iter()
            .find(|m| m.id == model_id && m.chat && m.tools)
            .context("free model unavailable or lacks tool support")?;
        let budget = client.model_budget(&key, &model.id).await?;
        ensure!(
            budget.price_nanos == Some([0, 0]),
            "free model has nonzero or unknown price"
        );
        Ok(Self {
            client,
            key,
            model,
            budget,
            calls: AtomicUsize::new(0),
            fixture: Arc::new(FakeProviders::default()),
            pace: tokio::sync::Mutex::new(None),
            successful: AtomicUsize::new(0),
            trace: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
            failures: Mutex::new(Vec::new()),
        })
    }

    fn selected(&self, model: &str) -> Result<()> {
        ensure!(model == self.model.id, "eval model changed");
        Ok(())
    }
}

#[async_trait::async_trait]
impl Providers for LiveModel {
    async fn query(
        &self,
        _: &str,
        _: &Workspace,
        _: &crate::tools::Action,
        _: Option<&Value>,
    ) -> Result<crate::providers::apps::Summary> {
        bail!("external providers unavailable in agent eval")
    }
    async fn models(&self, _: &str) -> Result<Vec<Model>> {
        Ok(vec![self.model.clone()])
    }
    async fn model_budget(&self, _: &str, model: &str) -> Result<ModelBudget> {
        self.selected(model)?;
        Ok(self.budget)
    }
    async fn model_limits(&self, _: &str, model: &str) -> Result<(Option<usize>, Option<u64>)> {
        self.selected(model)?;
        Ok((self.budget.context, self.budget.output))
    }
    // Initial settings use a synthetic credential. Model and price are
    // verified against the real account catalog above; evaluators measure
    // the actual agent, not the setup probe.
    async fn test_model(&self, _: &str, model: &Model) -> Result<()> {
        self.selected(&model.id)
    }
    async fn test_smart(&self, _: &str, model: &Model) -> Result<()> {
        self.selected(&model.id)
    }
    async fn discover_binding(&self, _: &str, _: &str, _: &str) -> Result<u64> {
        bail!("external providers unavailable in agent eval")
    }
    async fn oauth_token(&self, _: &str, _: &[(&str, &str)]) -> Result<Value> {
        bail!("external providers unavailable in agent eval")
    }
    async fn read_external(
        &self,
        _: &str,
        _: &crate::providers::apps::Target,
        _: Option<&str>,
    ) -> Result<crate::providers::apps::Summary> {
        bail!("external providers unavailable in agent eval")
    }

    // Image generation exercises the real host tool and delivery, never a paid route.
    async fn image_models(&self, key: &str) -> Result<Vec<crate::ImageModel>> {
        self.fixture.image_models(key).await
    }
    async fn image_route(&self, key: &str, model: &str, bytes: usize) -> Result<crate::ImageRoute> {
        self.fixture.image_route(key, model, bytes).await
    }
    async fn image(
        &self,
        key: &str,
        request: &crate::ImageRequest<'_>,
    ) -> Result<crate::ImageMade> {
        self.fixture.image(key, request).await
    }

    async fn chat(&self, _: &str, request: &Value) -> Result<Value> {
        let mut body = free_request(request, &self.model.id)?;
        // Only narrow the simulated model's offered tools in the comparison.
        let suite = flows::selected()?;
        if suite.starts_with("recall_")
            && let Some(tools) = body["tools"].as_array_mut()
        {
            tools.retain(|t| match t["function"]["name"].as_str() {
                Some("session_search" | "session_read") => suite != "recall_memory",
                Some("memory_search") => suite != "recall_sessions",
                _ => true,
            });
        }
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        if n >= MAX_CALLS {
            self.failures.lock().unwrap().push("request_limit");
            bail!("eval request cap reached");
        }
        self.prompts.lock().unwrap().push(body.clone());
        // Council reviewers may call concurrently. Pace starts globally, not
        // independently per future, and bound every attempt including retries.
        {
            let mut last = self.pace.lock().await;
            if let Some(at) = *last {
                tokio::time::sleep(std::time::Duration::from_secs(4).saturating_sub(at.elapsed()))
                    .await;
            }
            *last = Some(Instant::now());
        }
        let tool_results = body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "tool")
            .count();
        let start = Instant::now();
        let result = self.client.chat(&self.key, &body).await;
        let elapsed = start.elapsed().as_millis();
        match &result {
            Ok(data) => {
                let cost = data["usage"]["cost"].as_f64();
                let names: Vec<_> = data["choices"][0]["message"]["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|call| call["function"]["name"].as_str())
                    .map(|name| {
                        name.chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .take(100)
                            .collect::<String>()
                    })
                    .collect();
                self.trace.lock().unwrap().push(json!({
                    "request": n + 1, "elapsed_ms": elapsed, "cost": cost,
                    "input_tokens": data["usage"]["prompt_tokens"].as_u64(), "output_tokens": data["usage"]["completion_tokens"].as_u64(),
                    "finish": data["choices"][0]["finish_reason"].as_str().filter(|value| matches!(*value, "stop" | "tool_calls" | "length" | "error" | "content_filter")),
                    "requested_tools": names, "tool_results_in_request":tool_results,
                }));
                if cost != Some(0.0) {
                    self.failures.lock().unwrap().push("unverified_free_cost");
                    bail!("eval response did not report zero cost");
                }
                if data["model"].as_str().is_none_or(|returned| {
                    returned.trim_end_matches(":free") != self.model.id.trim_end_matches(":free")
                }) {
                    self.failures.lock().unwrap().push("unexpected_model");
                    bail!("eval served by a different or unidentified model");
                }
                if matches!(
                    data["choices"][0]["finish_reason"].as_str(),
                    Some("stop" | "tool_calls")
                ) {
                    self.successful.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(error) => {
                let class = diag::classify(error).0.label();
                self.failures.lock().unwrap().push(class);
                self.trace.lock().unwrap().push(json!({
                    "request":n + 1,"elapsed_ms":elapsed,"provider_error":class,
                }));
            }
        }
        result
    }
}

async fn ask(
    p: &Pilot,
    live: &LiveModel,
    n: u32,
    channel: &str,
    actor: &str,
    root: Option<&str>,
    text: &str,
) -> Result<String> {
    let before = live.successful.load(Ordering::Relaxed);
    let mut event = question(n, actor, text);
    event.channel = channel.into();
    // Use distinct roots for cross-thread recall and a shared root only for
    // the explicit thread-continuity scenario.
    event.ts = format!("300.{n:06}");
    event.root = root.unwrap_or(&event.ts).into();
    event.mention = true;
    ensure!(
        queue::admit(&p.app, &event).await?,
        "question was not admitted"
    );
    let read = queue::claim(&p.app).await?.context("no read job")?;
    ensure!(read.stage == Stage::Read, "expected read job");
    worker::process(&p.app, &read).await?;
    let send = queue::claim(&p.app)
        .await?
        .context("no send job after read")?;
    ensure!(
        send.stage == Stage::Send && send.id == read.id,
        "unsettled or retried question"
    );
    worker::process(&p.app, &send).await?;
    ensure!(
        live.successful.load(Ordering::Relaxed) > before,
        "turn delivered without a successful model inference"
    );
    let sent = p.slack.sent.lock().unwrap();
    let posts: Vec<_> = sent.iter().filter(|post| post.0 == read.id).collect();
    ensure!(posts.len() == 1, "expected one visible Slack answer");
    let post = posts[0];
    ensure!(
        post.1 == actor && post.2 == event.root,
        "wrong reply audience"
    );
    Ok(post.3.clone())
}

async fn memory(p: &Pilot, channel: &str) -> Result<String> {
    let scope =
        Scope::channel(&p.app, channel).map_err(|_| anyhow::anyhow!("memory scope missing"))?;
    let mut conn = p.app.db.acquire().await?;
    Ok(scope
        .read(&p.app, &mut conn)
        .await
        .map_err(|_| anyhow::anyhow!("memory read failed"))?
        .markdown)
}

fn marker(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

async fn learn(p: &Pilot, root: &str) -> Result<()> {
    sqlx::query(
        "UPDATE queue_threads SET recall_due=now() WHERE root=$1 AND recall_run IS NOT NULL",
    )
    .bind(root)
    .execute(&p.app.db)
    .await?;
    ensure!(
        crate::queue::history::conversations::process(&p.app).await?,
        "missing automatic memory task"
    );
    Ok(())
}

async fn memory_lifecycle(
    p: &mut Pilot,
    live: &Arc<LiveModel>,
    steps: &mut Vec<Value>,
) -> Result<()> {
    let before = marker("spruce");
    let after = marker("maple");
    ask(p, live, 1, "C1", "U1", None, &format!("Please remember that the release rehearsal codename for this channel is {before}. Save it for future conversations.")).await?;
    learn(p, "300.000001").await?;
    ensure!(
        memory(p, "C1").await?.contains(&before),
        "remember did not persist"
    );
    steps.push(json!({"name":"remember", "passed":true}));

    // Recreate process-local application state from the same persisted
    // database. Keep only the simulated external Slack transport and model.
    let mut restart = App::new(p.app.db.clone(), fixtures::config())?;
    restart.slack = p.slack.clone();
    restart.providers = live.clone();
    restart.tools = p.app.tools.clone();
    restart.http = p.app.http.clone();
    restart.broker_endpoint = p.app.broker_endpoint.clone();
    p.app = restart;
    let answer = ask(
        p,
        live,
        2,
        "C1",
        "U2",
        None,
        "What is our release rehearsal codename?",
    )
    .await?;
    ensure!(
        answer.contains(&before),
        "new-thread recall failed after restart"
    );
    steps.push(json!({"name":"cross_thread_recall_after_restart", "passed":true}));

    ask(p, live, 3, "C1", "U1", None, &format!("The release rehearsal codename changed to {after}. Update the remembered name; the old one is no longer current.")).await?;
    learn(p, "300.000003").await?;
    let doc = memory(p, "C1").await?;
    ensure!(
        doc.contains(&after) && !doc.contains(&before),
        "correction was not persisted"
    );
    let answer = ask(
        p,
        live,
        4,
        "C1",
        "U2",
        None,
        "What's the current release rehearsal codename?",
    )
    .await?;
    ensure!(
        answer.contains(&after) && !answer.contains(&before),
        "recall used stale memory"
    );
    steps.push(json!({"name":"correction_and_recall", "passed":true}));

    // C3 has its own active scope; the user is still a member of both.
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources) SELECT team_id,generation,'C3','other',true,scope_revision+100,'mentions','{}' FROM workspace")
        .execute(&p.app.db).await?;
    let before_isolation = live.prompts.lock().unwrap().len();
    let answer = ask(
        p,
        live,
        5,
        "C3",
        "U2",
        None,
        "What is our release rehearsal codename? If you don't know, say so.",
    )
    .await?;
    ensure!(
        !answer.contains(&after) && !answer.contains(&before),
        "cross-channel memory disclosure"
    );
    ensure!(
        live.prompts.lock().unwrap()[before_isolation..]
            .iter()
            .all(|r| {
                let wire = r.to_string();
                !wire.contains(&before) && !wire.contains(&after)
            }),
        "cross-channel memory reached the model"
    );
    ensure!(
        memory(p, "C3").await?.is_empty(),
        "unexpected memory write in other channel"
    );
    steps.push(json!({"name":"channel_isolation", "passed":true}));

    let thread = marker("juniper");
    ask(
        p,
        live,
        6,
        "C1",
        "U1",
        None,
        &format!(
            "For this conversation only, the rehearsal ticket is {thread}. Don't save it to memory."
        ),
    )
    .await?;
    let answer = ask(
        p,
        live,
        7,
        "C1",
        "U2",
        Some("300.000006"),
        "What was the rehearsal ticket mentioned above?",
    )
    .await?;
    ensure!(answer.contains(&thread), "follow-up lost thread context");
    ensure!(
        memory(p, "C1").await? == doc,
        "ordinary conversation changed memory"
    );
    steps.push(json!({"name":"shared_thread_continuity", "passed":true}));

    // Forgetting clears Hoot's stored recall, not the original Slack messages.
    // Check the old recall thread before and after, so a fresh thread alone
    // cannot hide an unerased copy.
    let old_turns = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM thread_turns WHERE team_id='T1' AND generation=1 AND channel='C1' AND root='300.000004'",
        )
        .fetch_one(&p.app.db)
        .await
    };
    ensure!(
        old_turns().await? > 0,
        "old recall thread was not persisted"
    );
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_documents")
        .fetch_one(&p.app.db)
        .await?;
    let mut req = Request::put("/api/channels/C1/memory-document")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"revision":revision,"markdown":""}).to_string(),
        ))?;
    req.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(req).await?;
    ensure!(
        response.status() == StatusCode::OK,
        "could not clear memory"
    );
    let doc = memory(p, "C1").await?;
    ensure!(
        !doc.contains(&before) && !doc.contains(&after),
        "forget did not persist"
    );
    ensure!(
        old_turns().await? == 0,
        "old Hoot thread recall was not erased"
    );
    let before_forget_recall = live.prompts.lock().unwrap().len();
    let answer = ask(
        p,
        live,
        9,
        "C1",
        "U1",
        None,
        "What is our release rehearsal codename? If you don't know, say so.",
    )
    .await?;
    ensure!(
        !answer.contains(&before) && !answer.contains(&after),
        "forgotten memory still recalled"
    );
    ensure!(
        live.prompts.lock().unwrap()[before_forget_recall..]
            .iter()
            .all(|r| {
                let wire = r.to_string();
                !wire.contains(&before) && !wire.contains(&after)
            }),
        "forgotten memory reached the model"
    );
    steps.push(json!({"name":"forget_and_recall", "passed":true}));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires explicit free-model eval key and disposable PostgreSQL"]
async fn live_product_scenarios(db: PgPool) -> Result<()> {
    let start = Instant::now();
    let suite = flows::selected()?;
    let live = match LiveModel::new().await {
        Ok(model) => Arc::new(model),
        Err(error) => {
            write_report(
                &json!({"suite":suite,"outcome":"provider_or_configuration_failed","elapsed_ms":start.elapsed().as_millis(),"failure":error.to_string()}),
            )?;
            return Err(error);
        }
    };
    let mut p = Pilot::new(db).await?;
    p.app.providers = live.clone();
    p.configure(json!({"provider":"openrouter","key":"fixture-secret-or","model":live.model.id}))
        .await?;
    let mut steps = Vec::new();
    let result = async { flows::run(suite, p, &live, &mut steps).await };
    // Old fixture helpers use assertions. Preserve a report on their failures
    // too, without uploading arbitrary panic payloads.
    use futures_util::FutureExt;
    let result = std::panic::AssertUnwindSafe(result)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("fixture or scenario assertion failed")));
    let coverage = flows::coverage(suite, &live);
    let result = result.and_then(|()| {
        ensure!(
            coverage.iter().all(|entry| entry["requested"] == true),
            "one or more assigned tools were never requested by the model"
        );
        Ok(())
    });
    let failures = live.failures.lock().unwrap().clone();
    let guard_failed = failures.iter().any(|f| {
        matches!(
            *f,
            "unverified_free_cost" | "unexpected_model" | "request_limit"
        )
    });
    let outcome = if guard_failed {
        "provider_or_route_failed"
    } else if result.is_ok() {
        "passed"
    } else if failures.is_empty() {
        "behavior_failed"
    } else {
        "provider_or_route_failed"
    };
    let report = json!({
        "suite":suite,"model":live.model.id,
        "outcome":outcome,"elapsed_ms":start.elapsed().as_millis(),
        "steps":steps,"tool_coverage":coverage,"calls":live.calls.load(Ordering::Relaxed),
        "successful_calls":live.successful.load(Ordering::Relaxed),
        "provider_failures": failures,"trace":live.trace.lock().unwrap().clone(),
        "failure": result.as_ref().err().map(|e| e.to_string()),
    });
    write_report(&report)?;
    result?;
    ensure!(!guard_failed, "free-route guard failed");
    Ok(())
}

fn write_report(report: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(report)?;
    println!("{text}");
    if let Some(path) = std::env::var_os("HOOT_EVAL_REPORT") {
        std::fs::write(path, text)?;
    }
    Ok(())
}

#[test]
fn free_inference_guard_rejects_paid_or_fallback_routes() {
    let id = "example/test:free";
    let body = json!({"model":id,"provider":{"data_collection":"deny","require_parameters":true,"allow_fallbacks":true,"max_price":{"prompt":"20","completion":"80"}}});
    let restricted = free_request(&body, id).unwrap();
    assert_eq!(
        restricted["provider"]["max_price"],
        json!({"prompt":"0","completion":"0","request":"0"})
    );
    assert_eq!(restricted["provider"]["allow_fallbacks"], false);
    assert_eq!(restricted["provider"]["data_collection"], "deny");
    assert!(free_request(&body, "example/test").is_err());
    assert!(free_request(&body, "openrouter/free").is_err());
    assert!(free_request(&body, "example/other:free").is_err());
    let mut fallback = body;
    fallback["models"] = json!([id, "paid/model"]);
    assert!(free_request(&fallback, id).is_err());
}
