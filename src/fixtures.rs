//! Synthetic data for offline request, authorization and database tests.
use crate::*;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub fn config() -> Config {
    Config {
        threads: Default::default(),
        audit_days: crate::config::AUDIT_DAYS,
        debug_transcripts: false,
        limits: Default::default(),
        council_model: None,
        team_id: "T1".into(),
        app_id: "A1".into(),
        bot_user_id: "UHOOT".into(),
        generation: 1,
        transport: crate::config::SlackTransport::Socket("socket-test".into()),
        bot_token: "bot-test".into(),
        client_id: "client".into(),
        linear_client: Some(("test-client".into(), "test-secret".into())),
        personal_oauth: None,
        mcp_reads: Default::default(),
        mcp_status: None,
        plugin_signatures: Default::default(),
        client_secret: "secret".into(),
        public_url: "https://hoot.example".into(),
        key_id: "key1".into(),
        key: [7; 32].into(),
        older_keys: Default::default(),
        database_url: String::new(),
        bind: "127.0.0.1:0".parse().unwrap(),
    }
}

pub async fn app(db: PgPool) -> App {
    app_with_providers(db, Arc::new(FakeProviders::default())).await
}
pub async fn app_with_providers(db: PgPool, providers: Arc<FakeProviders>) -> App {
    let mut app = App::new(db, config()).unwrap();
    app.slack = Arc::new(FakeSlack::default());
    mock_reads(&mut app, providers.clone()).await;
    app.providers = providers;
    initialize(&app).await.unwrap();
    app
}

pub async fn activate_channel(app: &App) {
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
        SELECT team_id,generation,channel,channel,active,scope_revision,reply_mode,pending_sources FROM workspace
        ON CONFLICT(team_id,generation,channel) DO UPDATE SET active=excluded.active,scope_revision=excluded.scope_revision,reply_mode=excluded.reply_mode")
        .execute(&app.db).await.unwrap();
}
#[derive(Default)]
pub struct FakeSlack {
    pub display_name: Mutex<Option<String>>,
    pub channel_members: Mutex<Option<Vec<(String, String)>>>,
    pub roots: Mutex<std::collections::HashMap<String, Value>>,
    pub thread_page: Mutex<Option<Value>>,
    pub recent_page: Mutex<Vec<Value>>,
    pub thread_reads: AtomicUsize,
    /// The same two, only for the next edit of a card.
    pub edit_limit: AtomicBool,
    pub edit_lost: AtomicBool,
    pub refuse_post: AtomicBool,
    /// The visible lines of waiting threads, posted and changed.
    pub waiting: Mutex<Vec<String>>,
    pub paws_notices: Mutex<Vec<(String, String)>>,
    pub invitations: Mutex<Vec<(String, String)>>,
    pub acknowledgements: Mutex<Vec<(String, String)>>,
    /// Emoji the agent chose: message and name. A withdrawn owl is `-owl`.
    pub reactions: Mutex<Vec<(String, String)>>,
    /// Files posted in a thread: root, name and bytes.
    pub shared: Mutex<Vec<(String, String, Vec<u8>)>>,
    pub pending_files: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    pub retry_share: AtomicBool,
    pub reject_reaction: AtomicBool,
    pub rate_limit: AtomicBool,
    pub audience_limit: AtomicBool,
    pub audience_calls: AtomicUsize,
    pub label_changed: tokio::sync::Notify,
    pub labels: Mutex<Vec<String>>,
    pub statuses: Mutex<Vec<(String, String, bool)>>,
    pub native_statuses: Mutex<Vec<(String, String, String)>>,
    pub native_status_changed: tokio::sync::Notify,
    pub status_timeout_once: AtomicBool,
    pub plan_posts: Mutex<Vec<Value>>,
    pub reject_plan: AtomicBool,
    pub reject_status: AtomicBool,
    /// Private uploads: name, title and bytes.
    pub files: Mutex<Vec<(String, String, Vec<u8>)>>,
    /// Inline visual posts: run, root and the exact chat.postMessage body.
    pub visuals: Mutex<Vec<(uuid::Uuid, String, Value)>>,
    /// Direct-message files: user, name and bytes.
    pub direct: Mutex<Vec<(String, String, Vec<u8>)>>,
    /// Ephemeral notices: channel, user and text.
    pub ephemerals: Mutex<Vec<(String, String, String)>>,
    pub choice_cards: Mutex<Vec<(String, String, String, Value)>>,
    pub supports_choices: AtomicBool,

    /// Slack answers missing_scope for files:write.
    pub missing_files_scope: AtomicBool,
    pub external: AtomicBool,
    pub removed: AtomicBool,
    pub offline: AtomicBool,
    /// Opt in to the real client's reuse of eligible members for read-only
    /// lookups. Off by default, so every lookup in a scenario asks the fake.
    pub remember_members: AtomicBool,
    pub members: slack::members::Members,
    pub member_lookups: AtomicUsize,
    pub socket_unavailable: AtomicBool,
    pub lost: AtomicBool,
    pub updates: Mutex<Vec<Value>>,
    pub sent: Mutex<Vec<(uuid::Uuid, String, String, String)>>,
}

#[async_trait]
impl Slack for FakeSlack {
    async fn thread(&self, job: &Job) -> Option<slack::Thread> {
        self.thread_reads.fetch_add(1, Ordering::Relaxed);
        let page = self.thread_page.lock().unwrap().clone().unwrap_or_else(|| {
            self.roots
                .lock()
                .unwrap()
                .get(&job.root)
                .cloned()
                .unwrap_or_else(
                    || json!({"messages":[{"ts":job.root,"user":"U1","text":"Synthetic alert"}]}),
                )
        });
        Some(slack::Thread::from_page(job, &page, "UHOOT"))
    }
    async fn invite(&self, channel: &str, url: &str) -> Result<()> {
        self.invitations
            .lock()
            .unwrap()
            .push((channel.into(), url.into()));
        Ok(())
    }
    async fn recent(&self, _: &str, query: &str) -> Result<Value> {
        Ok(json!(
            self.recent_page
                .lock()
                .unwrap()
                .iter()
                .filter(|message| {
                    message["text"]
                        .as_str()
                        .is_some_and(|text| text.to_lowercase().contains(&query.to_lowercase()))
                })
                .take(10)
                .collect::<Vec<_>>()
        ))
    }
    async fn upload_private(
        &self,
        name: &str,
        title: &str,
        data: Vec<u8>,
    ) -> Result<String, FileError> {
        if self.missing_files_scope.load(Ordering::Relaxed) {
            return Err(FileError::MissingScope);
        }
        let mut files = self.files.lock().unwrap();
        files.push((name.into(), title.into(), data));
        Ok(format!("F{:08}", files.len()))
    }
    async fn send_private(&self, user: &str, name: &str, data: Vec<u8>) -> Result<(), FileError> {
        if self.missing_files_scope.load(Ordering::Relaxed) {
            return Err(FileError::MissingScope);
        }
        self.direct
            .lock()
            .unwrap()
            .push((user.into(), name.into(), data));
        Ok(())
    }
    async fn stage_file(&self, _: &str, data: Vec<u8>) -> Result<String, FileError> {
        if self.missing_files_scope.load(Ordering::Relaxed) {
            return Err(FileError::MissingScope);
        }
        let id = format!("F{}", uuid::Uuid::new_v4().simple());
        self.pending_files.lock().unwrap().insert(id.clone(), data);
        Ok(id)
    }
    async fn share_file(
        &self,
        target: crate::FileTarget<'_>,
        name: &str,
        id: &str,
    ) -> Result<(), FileError> {
        if self.retry_share.swap(false, Ordering::Relaxed) {
            return Err(FileError::Retry);
        }
        let data = self
            .pending_files
            .lock()
            .unwrap()
            .remove(id)
            .ok_or(FileError::Failed)?;
        self.shared
            .lock()
            .unwrap()
            .push((target.root.into(), name.into(), data));
        Ok(())
    }
    async fn post_visual(&self, j: &Job, v: &VisualPost) -> Delivery {
        // The real body builder, so tests see the exact Slack payload.
        let Some(body) = crate::slack::visual_message(j.id, &j.actor, &j.channel, &j.root, v)
        else {
            return Delivery::Rejected;
        };
        self.visuals
            .lock()
            .unwrap()
            .push((j.id, j.root.clone(), body));
        let mut sent = self.sent.lock().unwrap();
        sent.push((j.id, j.actor.clone(), j.root.clone(), v.caption.clone()));
        if self.lost.swap(false, Ordering::Relaxed) {
            Delivery::Uncertain
        } else {
            Delivery::Sent(format!("200.{:06}", sent.len()))
        }
    }
    async fn paws_notice(&self, user: &str, text: &str) -> Delivery {
        self.paws_notices
            .lock()
            .unwrap()
            .push((user.into(), text.into()));
        Delivery::Sent("12345.001".into())
    }
    async fn waiting_line(&self, _: &Job, ts: Option<&str>, text: &str) -> Option<String> {
        self.waiting.lock().unwrap().push(text.into());
        Some(ts.unwrap_or("150.000001").into())
    }
    async fn personal_reply(&self, channel: &str, text: &str) -> Result<()> {
        self.ephemeral(channel, "", None, text).await
    }
    async fn choice_prompt(&self, job: &Job, blocks: &Value) -> Delivery {
        if !self.supports_choices.load(Ordering::Relaxed) {
            return Delivery::Rejected;
        }
        self.choice_cards.lock().unwrap().push((
            job.channel.clone(),
            job.actor.clone(),
            job.root.clone(),
            blocks.clone(),
        ));
        Delivery::Sent("123.000999".into())
    }
    async fn ephemeral(
        &self,
        channel: &str,
        user: &str,
        _: Option<&str>,
        text: &str,
    ) -> Result<()> {
        self.ephemerals
            .lock()
            .unwrap()
            .push((channel.into(), user.into(), text.into()));
        Ok(())
    }
    async fn verify(&self) -> Result<()> {
        ensure!(!self.removed.load(Ordering::Relaxed), "bot removed");
        Ok(())
    }
    async fn verify_socket(&self) -> Result<()> {
        ensure!(
            !self.socket_unavailable.load(Ordering::Relaxed),
            "socket offline"
        );
        Ok(())
    }
    async fn member(&self, id: &str) -> Result<Member> {
        self.member_lookups.fetch_add(1, Ordering::Relaxed);
        let member = if self.offline.load(Ordering::Relaxed) {
            Err(anyhow::anyhow!("Slack offline"))
        } else {
            Ok(Member {
                id: id.to_owned(),
                name: self
                    .display_name
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| id.to_owned()),
                team_id: "T1".into(),
                eligible: matches!(id, "U1" | "U2" | "U3"),
                admin: matches!(id, "U1" | "U3"),
            })
        };
        self.members.observe("T1", id, &member);
        member
    }
    async fn recent_member(&self, id: &str) -> Result<Member> {
        let remembered = self
            .remember_members
            .load(Ordering::Relaxed)
            .then(|| self.members.recent("T1", id))
            .flatten();
        match remembered {
            Some(member) => Ok(member),
            None => self.member(id).await,
        }
    }
    async fn channel(&self, id: &str, actor: Option<&str>) -> Result<Channel> {
        self.audience_calls.fetch_add(1, Ordering::Relaxed);
        if self.audience_limit.load(Ordering::Relaxed) {
            return Err(crate::diag::Fault::new(
                crate::diag::Class::RateLimited,
                "Slack rate limited",
            )
            .into());
        }
        self.verify().await?;
        ensure!(
            matches!(id, "C1" | "C3") && !self.external.load(Ordering::Relaxed),
            "channel unavailable"
        );
        if let Some(actor) = actor {
            ensure!(self.member(actor).await?.eligible, "ineligible");
            if let Some(members) = self.channel_members.lock().unwrap().as_ref() {
                ensure!(members.contains(&(id.into(), actor.into())), "not a member");
            }
        }
        Ok(Channel {
            id: id.into(),
            name: "engineering".into(),
        })
    }
    async fn channels(&self) -> Result<Vec<Channel>> {
        Ok(vec![self.channel("C1", None).await?])
    }
    async fn react(&self, _: &Job, ts: &str, emoji: &str) -> Result<(), &'static str> {
        if emoji == "unknown" {
            return Err("This workspace has no emoji with that name.");
        }
        self.reactions
            .lock()
            .unwrap()
            .push((ts.into(), emoji.into()));
        Ok(())
    }
    async fn withdraw_acknowledgement(&self, j: &Job) -> Result<()> {
        self.reactions
            .lock()
            .unwrap()
            .push((j.ts.clone(), "-owl".into()));
        Ok(())
    }
    async fn acknowledge(&self, j: &Job) -> Result<bool> {
        if j.root == j.ts {
            self.roots.lock().unwrap().insert(
                j.root.clone(),
                json!({"messages":[{"ts":j.root,"user":j.actor,"text":j.text}]}),
            );
        }
        self.acknowledgements
            .lock()
            .unwrap()
            .push((j.channel.clone(), j.ts.clone()));
        ensure!(
            !self.reject_reaction.load(Ordering::Relaxed),
            "missing scope"
        );
        Ok(true)
    }
    async fn working(&self, j: &Job, status: &str) -> Result<()> {
        self.labels.lock().unwrap().push(status.into());
        self.label_changed.notify_one();
        self.statuses
            .lock()
            .unwrap()
            .push((j.channel.clone(), j.root.clone(), !status.is_empty()));
        self.native_statuses.lock().unwrap().push((
            j.channel.clone(),
            j.root.clone(),
            if status.is_empty() {
                "active"
            } else {
                "processing"
            }
            .into(),
        ));
        ensure!(!self.reject_status.load(Ordering::Relaxed), "unsupported");
        Ok(())
    }
    async fn agent_status(&self, j: &Job, status: &str) -> Result<()> {
        self.native_statuses.lock().unwrap().push((
            j.channel.clone(),
            j.root.clone(),
            status.into(),
        ));
        self.native_status_changed.notify_one();
        if self.status_timeout_once.swap(false, Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        ensure!(!self.reject_status.load(Ordering::Relaxed), "unsupported");
        Ok(())
    }
    async fn plan_post(&self, body: &Value) -> Delivery {
        if self.reject_plan.load(Ordering::Relaxed) || self.reject_status.load(Ordering::Relaxed) {
            return Delivery::Rejected;
        }
        if self.rate_limit.swap(false, Ordering::Relaxed) {
            return Delivery::Retry;
        }
        let mut posts = self.plan_posts.lock().unwrap();
        posts.push(body.clone());
        if self.lost.swap(false, Ordering::Relaxed) {
            Delivery::Uncertain
        } else {
            Delivery::Sent(format!("300.{:06}", posts.len()))
        }
    }
    async fn plan_update(&self, body: &Value) -> EditDelivery {
        if self.reject_plan.load(Ordering::Relaxed) || self.reject_status.load(Ordering::Relaxed) {
            return EditDelivery::Rejected("slack_rejected");
        }
        self.update(body).await
    }
    async fn replace_login(&self, hook: &str, status: &str) -> bool {
        assert!(crate::slack::response_hook(hook));
        self.updates
            .lock()
            .unwrap()
            .push(json!({"text":status,"blocks":[]}));
        true
    }
    async fn update_private(
        &self,
        body: &Value,
        _hook: Option<&str>,
        _progress: bool,
    ) -> EditDelivery {
        assert!(body["user"].is_string());
        self.update(body).await
    }
    async fn update(&self, body: &Value) -> EditDelivery {
        self.updates.lock().unwrap().push(body.clone());
        if self.rate_limit.swap(false, Ordering::Relaxed)
            || self.edit_limit.swap(false, Ordering::Relaxed)
        {
            EditDelivery::RetryAfter(90)
        } else if self.lost.swap(false, Ordering::Relaxed)
            || self.edit_lost.swap(false, Ordering::Relaxed)
        {
            EditDelivery::Uncertain
        } else {
            EditDelivery::Applied(body["ts"].as_str().unwrap().into())
        }
    }
    async fn post(&self, j: &Job, text: &str) -> Delivery {
        if self.rate_limit.swap(false, Ordering::Relaxed) {
            return Delivery::Retry;
        }
        if self.refuse_post.swap(false, Ordering::Relaxed) {
            return Delivery::Rejected;
        }
        let text = j
            .slack_parts
            .as_ref()
            .map_or_else(|| text.to_owned(), |parts| parts[0].join("\n"));
        let mut sent = self.sent.lock().unwrap();
        sent.push((
            j.part_id.unwrap_or(j.id),
            j.actor.clone(),
            j.root.clone(),
            text,
        ));
        if self.lost.swap(false, Ordering::Relaxed) {
            Delivery::Uncertain
        } else {
            Delivery::Sent(format!("200.{:06}", sent.len()))
        }
    }
    async fn reconcile(&self, j: &Job) -> Result<Option<String>> {
        Ok(self
            .sent
            .lock()
            .unwrap()
            .iter()
            .position(|s| s.0 == j.part_id.unwrap_or(j.id))
            .map(|i| format!("200.{:06}", i + 1)))
    }
}

#[derive(Default)]
pub struct FakeProviders {
    pub revoke_vision: AtomicBool,
    pub offer_vision: AtomicBool,
    pub slow_chat: AtomicBool,
    pub chat_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub next_cost: Mutex<Option<f64>>,
    pub deny_chat: AtomicBool,
    pub deny_embeddings: AtomicBool,
    pub grants: Mutex<Vec<String>>,
    pub refresh_scope: Mutex<Option<String>>,
    pub choices: Mutex<std::collections::VecDeque<Value>>,
    pub calls: Mutex<Vec<(String, bool)>>,
    pub next_result: Mutex<Option<Value>>,
    pub completed: AtomicBool,
    /// Reads of the default source's open issues (Linear `OpenIssues`),
    /// the read the scripted model makes when nothing else is queued.
    pub reads: Mutex<Vec<String>>,
    pub prompts: Mutex<Vec<Value>>,
    /// When each chat request reached the fake, before any `chat_gate`.
    pub arrived_at: Mutex<Vec<std::time::Instant>>,
    pub fail_issues: AtomicBool,
    pub issue_detail_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub fail_unexpected: AtomicBool,
    pub fail_logs: AtomicBool,
    pub external: Mutex<Vec<String>>,
    pub images: Mutex<FakeImages>,
}

/// The image provider as a test sets it up. Nothing is requested for real.
#[derive(Default)]
pub struct FakeImages {
    /// The listed price of one picture. `None` means no price can be read.
    pub listed_micro_usd: Option<u64>,
    /// What each request answers, in order: the cost the provider reports
    /// with a valid PNG, or a failure. An empty queue fails the test.
    pub(crate) answers: std::collections::VecDeque<Result<Option<u64>, crate::diag::Fault>>,
    /// Model, pinned provider, prompt and timeout of every request made.
    pub requests: Vec<(String, String, String, std::time::Duration)>,
    /// Price lookups, as model and prompt bytes.
    pub lookups: Vec<(String, usize)>,
}
#[async_trait]
impl Providers for FakeProviders {
    async fn query(
        &self,
        _key: &str,
        _w: &crate::Workspace,
        a: &crate::tools::Action,
        commit: Option<&Value>,
    ) -> Result<crate::providers::apps::Summary> {
        assert!(
            !self.fail_unexpected.load(Ordering::Relaxed),
            "unexpected outbound provider request"
        );
        let (provider, op, input) = match a {
            Action::Plugin(i) => (i.plugin.as_str(), i.operation.as_str(), &i.args),
            _ => (a.provider(), "", &Value::Null),
        };
        if op == "issue" {
            self.external.lock().unwrap().push("workspace".into());
        } else {
            self.calls
                .lock()
                .unwrap()
                .push((provider.into(), commit.is_some()));
        }
        if let Some(data) = self.next_result.lock().unwrap().take() {
            return Ok(crate::providers::apps::Summary {
                data,
                link: String::new(),
            });
        }
        if op == "OpenIssues" {
            self.reads.lock().unwrap().push(provider.into());
            ensure!(
                !self.fail_issues.load(Ordering::Relaxed),
                "issue list unavailable"
            );
        }
        if op == "issue" {
            let gate = self.issue_detail_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
        }
        use crate::tools::Action;
        let issue = json!({"source":"linear","project":null,"identifier":"ENG-42","title":"Timeout","state":"Todo"});
        let project = json!({"id":"original","name":"Checkout","status":"Active","teams":["ENG"],"more_teams":false});
        let data = match op {
            "issue" => Some(issue),
            "Search" => Some(json!({"issues":[],"more":false})),
            "Projects" => Some(json!({"projects":[project],"next_cursor":null})),
            "Teams" => Some(
                json!({"teams":[{"id":"team","name":"Engineering","key":"ENG"}],"next_cursor":null}),
            ),
            "GetProject" => {
                let mut p = project;
                p["start_date"] = Value::Null;
                p["target_date"] = Value::Null;
                Some(p)
            }
            "OpenIssues" => Some(json!({"issues":[issue],"next_cursor":null})),
            _ if commit.is_some() => Some(issue),
            "Comment" => {
                Some(json!({"issue_id":"one","project":null,"identifier":input["identifier"]}))
            }
            "Create" if input["project"].is_null() && input["team"].is_null() => Some(
                json!({"clarification":"Which team key should own the issue? A project is optional."}),
            ),
            "Create" if input["project"].is_null() => {
                Some(json!({"team":input["team"],"team_id":"team","project":null}))
            }
            "Create" => Some(
                json!({"team_id":"team","project_name":"Checkout","team":"ENG","project":if self.completed.load(Ordering::Relaxed){"changed"}else{"original"}}),
            ),
            _ => None,
        };
        if let Some(data) = data {
            return Ok(crate::providers::apps::Summary {
                data,
                link: if commit.is_some() {
                    "https://linear.app/team/issue/ENG-42".into()
                } else {
                    String::new()
                },
            });
        }
        if op == "Follow" {
            let done = self.completed.load(Ordering::Relaxed);
            return Ok(crate::providers::apps::Summary {
                data: json!({"issue_id":"11111111-2222-4333-8444-555555555555","identifier":input["identifier"],"project":null,"type":if done{"completed"}else{"started"},"state":if done{"Done"}else{"Active"},"prs":["https://github.com/team/repo/pull/2"]}),
                link: String::new(),
            });
        }
        Ok(crate::providers::apps::Summary {
            data: serde_json::json!({"source":a.provider(),"committed":commit.is_some()}),
            link: String::new(),
        })
    }
    async fn model_budget(&self, _: &str, model: &str) -> Result<crate::ModelBudget> {
        let vision = model == "openai/gpt-4o";
        Ok(crate::ModelBudget {
            context: vision.then_some(128000),
            output: None,
            price_nanos: vision.then_some([10000, 40000]),
            tool_choice: true,
            vision,
        })
    }

    async fn vision_allowed(&self, _: &str, model: &str, _: [u64; 2]) -> bool {
        model == "openai/gpt-4o" && !self.revoke_vision.load(Ordering::Relaxed)
    }

    async fn models(&self, key: &str) -> Result<Vec<Model>> {
        ensure!(key != "bad", "invalid key");
        Ok(["google/flash", "other/chat", "bad/model"]
            .into_iter()
            .chain(
                self.offer_vision
                    .load(Ordering::Relaxed)
                    .then_some("openai/gpt-4o"),
            )
            .map(|id| Model {
                context_length: None,
                max_completion: None,
                id: id.into(),
                name: id.into(),
                tools: matches!(id, "google/flash" | "openai/gpt-4o"),
                chat: id != "bad/model",
            })
            .collect())
    }
    async fn test_smart(&self, _key: &str, _model: &Model) -> Result<()> {
        ensure!(
            !self.deny_chat.load(Ordering::Relaxed),
            "smart_probe_unavailable"
        );
        Ok(())
    }
    async fn test_model(&self, key: &str, model: &Model) -> Result<()> {
        ensure!(key != "bad" && model.chat, "invalid chat model");
        Ok(())
    }
    async fn discover_binding(&self, _plugin: &str, jwt: &str, login: &str) -> Result<u64> {
        ensure!(
            jwt.starts_with("Bearer ey") && login == "acme",
            "invalid installation"
        );
        Ok(7)
    }
    async fn oauth_token(&self, plugin: &str, form: &[(&str, &str)]) -> Result<Value> {
        ensure!(plugin == "linear", "unknown provider");
        let values: std::collections::HashMap<_, _> = form.iter().copied().collect();
        ensure!(
            values["client_id"] == "test-client" && values["client_secret"] == "test-secret",
            "bad client"
        );
        let grant = values["grant_type"];
        self.grants.lock().unwrap().push(grant.into());
        match grant {
            "authorization_code" => {
                ensure!(
                    values["code"] == "good"
                        && values["redirect_uri"] == "https://hoot.example/auth/linear/callback",
                    "bad callback"
                );
                Ok(json!({"access_token":"original","refresh_token":"refresh1","expires_in":86400}))
            }
            "refresh_token" => {
                ensure!(values["refresh_token"] == "refresh1", "bad refresh");
                let mut response =
                    json!({"access_token":"rotated","refresh_token":"refresh2","expires_in":86400});
                if let Some(scope) = self.refresh_scope.lock().unwrap().take() {
                    response["scope"] = json!(scope);
                }
                Ok(response)
            }
            _ => anyhow::bail!("bad grant"),
        }
    }
    async fn read_external(
        &self,
        key: &str,
        target: &providers::apps::Target,
        id: Option<&str>,
    ) -> Result<providers::apps::Summary> {
        ensure!(
            key.starts_with("fixture-secret")
                || key.starts_with("app:123:7:")
                || matches!(key, "Bearer original" | "Bearer rotated"),
            "bad key"
        );
        if let Some(issue) = id {
            ensure!(issue == "ENG-42", "wrong issue");
        }
        self.external.lock().unwrap().push(target.id().into());
        Ok(providers::apps::Summary {
            data: json!({"state":"OK"}),
            link: format!("https://example.org/{}", target.provider()),
        })
    }
    async fn image_models(&self, key: &str) -> Result<Vec<crate::ImageModel>> {
        ensure!(key != "bad", "invalid key");
        Ok(["maker/painter", "maker/dear"]
            .into_iter()
            .map(|id| crate::ImageModel {
                id: id.into(),
                name: id.into(),
            })
            .collect())
    }
    async fn image_route(
        &self,
        _key: &str,
        model: &str,
        prompt_bytes: usize,
    ) -> Result<crate::ImageRoute> {
        let mut images = self.images.lock().unwrap();
        images.lookups.push((model.into(), prompt_bytes));
        let micro_usd = images.listed_micro_usd.ok_or_else(|| {
            crate::diag::Fault::new(crate::diag::Class::Rejected, "no priced PNG route")
        })?;
        Ok(crate::ImageRoute {
            provider: "studio".into(),
            // The test model "maker/dear" always lists above the default cap.
            micro_usd: if model == "maker/dear" {
                900_000
            } else {
                micro_usd
            },
            resolution: true,
        })
    }
    async fn image(
        &self,
        _key: &str,
        request: &crate::ImageRequest<'_>,
    ) -> Result<crate::ImageMade> {
        let mut images = self.images.lock().unwrap();
        images.requests.push((
            request.model.into(),
            request.route.provider.clone(),
            request.prompt.into(),
            request.timeout,
        ));
        let answer = images
            .answers
            .pop_front()
            .expect("unexpected paid image request");
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(b"generated picture bytes");
        Ok(crate::ImageMade {
            png,
            cost_micro_usd: answer?,
        })
    }
    async fn embed(&self, _key: &str, body: &Value) -> Result<Value> {
        anyhow::ensure!(!self.deny_embeddings.load(Ordering::Relaxed), "offline");
        let data: Vec<_> = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let mut embedding = vec![0.0f32; 1536];
                embedding[usize::from(text.as_str().unwrap().contains("unrelated"))] = 1.0;
                json!({"index":i,"embedding":embedding})
            })
            .collect();
        Ok(json!({"data":data,"usage":{"prompt_tokens":5,"cost":0.000001}}))
    }
    async fn chat(&self, _key: &str, request: &Value) -> Result<Value> {
        if self.deny_chat.load(Ordering::Relaxed) {
            return Err(
                crate::diag::Fault::new(crate::diag::Class::Unauthorized, "PLANTED-ERROR").into(),
            );
        }
        assert!(
            !self.fail_unexpected.load(Ordering::Relaxed)
                || !self.choices.lock().unwrap().is_empty(),
            "unexpected outbound model request"
        );
        self.arrived_at
            .lock()
            .unwrap()
            .push(std::time::Instant::now());
        let gate = self.chat_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if self.slow_chat.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
        }
        self.prompts.lock().unwrap().push(request.clone());
        let messages = request["messages"].as_array().unwrap();
        let content = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap_or_default();
        let envelope = serde_json::from_str::<Value>(content).unwrap_or_default();
        // Earlier answers are messages of the conversation. A synthesis or
        // triage request still quotes them in its envelope.
        let quoted = envelope["untrusted_slack_thread"]["replies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["author"] == "Hoot")
            .count();
        let prior = quoted
            + messages
                .iter()
                .filter(|m| m["role"] == "assistant" && m["tool_calls"].is_null())
                .count();
        let mut choices = self.choices.lock().unwrap();
        let choice = if let Some(choice) = choices.pop_front() {
            choice
        } else if request.get("tools").is_some()
            && messages.last().unwrap()["role"] == "user"
            && prior == 0
        {
            let (name, args) = ("slack_read_channel", "{}");
            json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
                "id":"call","type":"function","function":{"name":name,"arguments":args}
            }]}})
        } else {
            json!({"finish_reason":"stop","message":{"role":"assistant",
                "content":format!("42 timeouts. Earlier answers: {prior}")}})
        };
        if choice["temporary"] == true {
            return Err(crate::providers::retry::temporary());
        }
        let offered = |name: &str| {
            request["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
        };
        let choice = if offered("tool_search") {
            let searched = messages
                .iter()
                .filter_map(|message| message["tool_calls"].as_array())
                .flatten()
                .filter(|call| call["function"]["name"] == "tool_search")
                .filter_map(|call| {
                    serde_json::from_str::<Value>(call["function"]["arguments"].as_str()?).ok()
                })
                .filter_map(|args| args["query"].as_str().map(str::to_owned))
                .collect::<std::collections::HashSet<_>>();
            let calls = choice["message"]["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| call["function"]["name"].as_str())
                .filter(|name| {
                    name.contains('_')
                        && !offered(name)
                        && !crate::agent::reserved(name)
                        && !searched.contains(*name)
                })
                .collect::<std::collections::BTreeSet<_>>();
            if calls.is_empty() {
                choice
            } else {
                let calls = calls.into_iter().enumerate().map(|(index, name)| {
                    json!({"id":format!("find_{index}_{name}"),"type":"function",
                        "function":{"name":"tool_search","arguments":json!({"query":name}).to_string()}})
                }).collect::<Vec<_>>();
                choices.push_front(choice);
                json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":calls}})
            }
        } else {
            choice
        };
        let cost = if offered("submit") || request["response_format"]["type"] == "json_object" {
            0.00004
        } else {
            self.next_cost.lock().unwrap().take().unwrap_or(0.001)
        };
        Ok(
            json!({"choices":[choice],"model":request["model"],"id":"simulated",
            "usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"cost":cost}}),
        )
    }
}

/// An App whose pool never connects. Database calls fail quickly.
pub fn offline_app() -> App {
    let db = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://hoot@127.0.0.1:1/offline")
        .unwrap();
    App::new(db, config()).unwrap()
}

/// A claimed read job in C1 whose question names a private marker.
pub fn job(root: &str) -> Job {
    Job {
        mention: true,
        deadline: chrono::Utc::now() + chrono::Duration::seconds(90),
        watch_parent: None,
        proposal: None,
        edit_of: None,
        part_id: None,
        slack_parts: None,
        scheduled: false,
        mcp_ticket: None,
        choice_resume: None,
        paused: Default::default(),
        engaged: Default::default(),
        quiet: Default::default(),
        acted: Default::default(),
        repository_job: None,
        claim_ms: 0,
        delay_ms: 0,
        claimed: None,
        audience: Default::default(),
        recalled: Default::default(),
        exchange: Default::default(),
        metrics: Default::default(),
        transcript: Default::default(),
        id: uuid::Uuid::new_v4(),
        token: uuid::Uuid::new_v4(),
        team_id: "T1".into(),
        generation: 1,
        channel: "C1".into(),
        root: root.into(),
        actor: "U2".into(),
        ts: root.into(),
        text: "private-question about checkout".into(),
        scope_revision: 1,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: "northstar".into(),
        project: "checkout".into(),
        project_id: "42".into(),
        environment: "production".into(),
        stage: Stage::Send,
        answer: Some("private-answer".into()),
        attempts: 1,
        grants: None,
    }
}

/// The grants the `legacy_v1` migration mapping derives from a workspace's
/// provider columns and pending sources, for offline tests that describe a
/// channel with those columns. `src/pilot/grants.rs` checks this against
/// the SQL mapping. The mapping still derives a `datadog` row from the
/// retired `datadog_site` column of old installations; Hoot no longer reads
/// that column or bundles the plugin, so this fixture leaves it out.
pub fn granted(mut w: Workspace) -> Workspace {
    let grant = |plugin: &str, operation, resource: Value, caps: &[&str], revision| Grant {
        plugin: plugin.into(),
        connection: "shared".into(),
        operation,
        resource,
        capabilities: caps.iter().map(|c| (*c).to_owned()).collect(),
        revision,
        approved: !w.pending_sources.iter().any(|p| p == plugin),
    };
    let mut grants = Vec::new();
    if !w.project_id.is_empty() {
        let caps: &[&str] = if w.project_id == "*" {
            &["sentry", "sentry_all"]
        } else {
            &["sentry", "sentry_fixed"]
        };
        grants.push(grant(
            "sentry",
            Access::Read,
            json!({"org":w.org,"project":w.project,"project_id":w.project_id,"environment":w.environment}),
            caps,
            1,
        ));
    }
    if !w.linear_scope.is_empty() {
        let scope = json!({ "scope": w.linear_scope });
        grants.push(grant("linear", Access::Read, scope.clone(), &["linear"], 1));
        if w.linear_writes {
            grants.push(grant(
                "linear",
                Access::Write,
                scope,
                &["linear", "writer"],
                1,
            ));
        }
    }
    w.grants = sqlx::types::Json(grants);
    w
}

async fn mock_reads(app: &mut App, providers: Arc<FakeProviders>) {
    use axum::{Router, http::StatusCode, response::IntoResponse};
    // Reads that bypass `Providers` reach this endpoint. No fixture serves
    // one, so any such request is refused rather than answered.
    async fn serve() -> axum::response::Response {
        StatusCode::FORBIDDEN.into_response()
    }
    let router = Router::new()
        .fallback(axum::routing::get(serve).post(serve))
        .with_state(providers);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    app.http = crate::broker::tests::client();
    Arc::get_mut(&mut app.tools).unwrap().endpoint =
        Some(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
}
