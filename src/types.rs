use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Workspace {
    pub team_id: String,
    pub generation: i64,
    pub active: bool,
    pub channel: String,
    pub scope_revision: i64,
    pub model_revision: i64,
    pub model: String,
    pub tools: bool,
    pub org: String,
    pub project: String,
    pub project_id: String,
    pub environment: String,
    pub revision: i64,
    pub linear_scope: String,
    pub linear_oauth: bool,
    pub linear_writes: bool,
    pub reply_mode: String,
    #[sqlx(default)]
    pub new_channel_mode: String,
    #[sqlx(default)]
    pub new_channel_mode_locked: bool,
    #[sqlx(default)]
    pub new_channel_writes: String,
    pub pending_sources: Vec<String>,
    /// Every grant of this channel scope, approved or not. Read from the
    /// `channel_workspace` view. Empty when loaded from `workspace` alone.
    #[sqlx(default)]
    pub grants: sqlx::types::Json<Vec<Grant>>,
}

/// Read or write access to one plugin connection. Grants compare as a
/// whole, so a changed resource or connection never matches an older one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

/// A durable channel grant from `channel_grants`. The host reads only these
/// fields, so a new plugin connection needs no schema or code change here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub plugin: String,
    pub connection: String,
    pub operation: Access,
    pub resource: serde_json::Value,
    pub capabilities: Vec<String>,
    pub revision: i64,
    pub approved: bool,
}

impl Grant {
    /// The same connection, operation and resource scope. Approval and the
    /// credential revision are checked separately.
    pub fn covers(&self, other: &Grant) -> bool {
        self.plugin == other.plugin
            && self.connection == other.connection
            && self.operation == other.operation
            && self.resource == other.resource
    }
}

impl Workspace {
    /// Approved grants only. Unapproved rows describe saved but pending sources.
    pub fn approved(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter().filter(|g| g.approved)
    }

    /// The approved grant of `plugin` for `access`, if any.
    pub fn grant(&self, plugin: &str, access: Access) -> Option<&Grant> {
        self.approved()
            .find(|g| g.plugin == plugin && g.operation == access)
    }

    /// Whether an approved grant of `plugin` names `capability`.
    pub fn capable(&self, plugin: &str, capability: &str) -> bool {
        self.approved()
            .any(|g| g.plugin == plugin && g.capabilities.iter().any(|c| c == capability))
    }

    /// Worker snapshots must never advertise a saved but unapproved
    /// connection. Providers that still read legacy workspace columns see
    /// them only while the matching grant is approved. Removed with the
    /// provider cutovers.
    pub(crate) fn for_channel(mut self) -> Self {
        self.org.clear();
        self.project.clear();
        self.project_id.clear();
        self.environment.clear();
        let read = |w: &Self, plugin: &str| w.grant(plugin, Access::Read).is_some();
        let paired = crate::providers::connection::id();
        if !read(&self, paired) {
            self.linear_scope.clear();
            self.linear_oauth = false;
        }
        if self.grant(paired, Access::Write).is_none() {
            self.linear_writes = false;
        }
        self
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub team_id: String,
    pub eligible: bool,
    pub admin: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Delivery {
    Sent(String),
    Retry,
    Rejected,
    Uncertain,
}
#[derive(Debug, PartialEq, Eq)]
pub enum EditDelivery {
    Applied(String),
    RetryAfter(u32),
    Uncertain,
    Rejected(&'static str),
}
/// One inline visual. Every field is plain text or an opaque Slack or Hoot ID.
/// The HTML source never travels with a post.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualPost {
    pub file_id: String,
    pub handle: String,
    pub title: String,
    pub caption: String,
    pub alt_text: String,
    pub version: i32,
    /// A picture from the image model, which has no HTML to download.
    #[serde(default)]
    pub generated: bool,
}
/// Hoot binds the attachment to the worker's installation and thread.
#[derive(Clone, Copy)]
pub struct FileTarget<'a> {
    pub team_id: &'a str,
    pub generation: i64,
    pub channel: &'a str,
    pub root: &'a str,
}

impl<'a> From<&'a Job> for FileTarget<'a> {
    fn from(job: &'a Job) -> Self {
        Self {
            team_id: &job.team_id,
            generation: job.generation,
            channel: &job.channel,
            root: &job.root,
        }
    }
}

/// Why a Slack file call failed, without any Slack response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileError {
    /// The bot token lacks files:write (or im:write for direct messages).
    MissingScope,
    /// Rate limited or interrupted before Slack confirmed anything.
    Retry,
    Failed,
}
impl FileError {
    /// A stable log reason. Never a Slack response body.
    pub fn reason(self) -> &'static str {
        match self {
            Self::MissingScope => "missing_scope",
            Self::Retry => "retry",
            Self::Failed => "upload_failed",
        }
    }
}
impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MissingScope => "Slack file scope missing",
            Self::Retry => "Slack file upload interrupted",
            Self::Failed => "Slack file upload failed",
        })
    }
}
impl std::error::Error for FileError {}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub event_id: String,
    pub team_id: String,
    pub channel: String,
    pub root: String,
    pub actor: String,
    pub ts: String,
    pub text: String,
    pub mention: bool,
}
impl Event {
    /// Posted by another app. See [`Job::automated`].
    pub(crate) fn automated(&self) -> bool {
        app_id(&self.actor)
    }
}
/// Slack gives apps bot IDs. People are always U or W.
pub(crate) fn app_id(actor: &str) -> bool {
    actor.starts_with('B')
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Stage {
    Read,
    Send,
    Reconcile,
    Sent,
    /// Only leased to learn from a message that Hoot left unanswered.
    Cancelled,
}
impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Send => "send",
            Self::Reconcile => "reconcile",
            Self::Sent => "sent",
            Self::Cancelled => "cancelled",
        }
    }
}
#[derive(Clone, sqlx::FromRow)]
pub struct Job {
    /// Only populated by the host for repository reads on a child lease.
    #[sqlx(skip)]
    pub(crate) repository_job: Option<uuid::Uuid>,
    #[sqlx(default)]
    pub(crate) claim_ms: i64,
    #[sqlx(default)]
    pub(crate) delay_ms: i64,
    #[sqlx(skip)]
    pub(crate) claimed: Option<std::time::Instant>,
    #[sqlx(skip)]
    pub(crate) audience: std::sync::Arc<crate::policy::audience::Audience>,
    #[sqlx(default)]
    pub scheduled: bool,
    #[sqlx(default)]
    pub mcp_ticket: Option<uuid::Uuid>,
    #[sqlx(skip)]
    pub(crate) choice_resume: Option<std::sync::Arc<crate::worker::resume::ResumeState>>,
    #[sqlx(skip)]
    pub paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Smart mode decided this thread follow-up is addressed to Hoot. Set by
    /// the worker after triage, never from tool or model data.
    #[sqlx(skip)]
    pub(crate) engaged: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Smart mode picked up a message nobody addressed to Hoot. The run shows
    /// nothing in Slack until it has something to say, and can end silently.
    #[sqlx(skip)]
    pub(crate) quiet: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set once this attempt has dispatched a tool or plugin call. The queue
    /// never repeats such an attempt on its own, because a second run could
    /// repeat a write, a prompt or a saved note.
    #[sqlx(skip)]
    pub(crate) acted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub part_id: Option<uuid::Uuid>,
    pub slack_parts: Option<sqlx::types::Json<Vec<Vec<String>>>>,
    #[sqlx(json)]
    pub recalled: std::sync::Arc<std::sync::Mutex<Vec<(uuid::Uuid, i64)>>>,
    /// What this attempt read from connected apps, saved with its answer.
    #[sqlx(skip)]
    pub(crate) exchange: std::sync::Arc<std::sync::Mutex<Vec<rig_agent::completion::Message>>>,
    #[sqlx(skip)]
    pub(crate) metrics: crate::recall_metrics::Recorder,
    #[sqlx(skip)]
    pub(crate) transcript: std::sync::Arc<std::sync::Mutex<crate::agent::Transcript>>,
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub mention: bool,
    pub watch_parent: Option<uuid::Uuid>,
    pub edit_of: Option<uuid::Uuid>,
    pub proposal: Option<serde_json::Value>,
    pub id: uuid::Uuid,
    pub token: uuid::Uuid,
    pub team_id: String,
    pub generation: i64,
    pub channel: String,
    pub root: String,
    pub actor: String,
    pub ts: String,
    pub text: String,
    pub scope_revision: i64,
    pub model_revision: i64,
    pub model: String,
    pub tools: bool,
    pub org: String,
    pub project: String,
    pub project_id: String,
    pub environment: String,
    pub stage: Stage,
    pub answer: Option<String>,
    pub attempts: i32,
    /// The approved grants at admission. `None` only for a run written before
    /// grants existed and not backfilled, which every check denies.
    #[sqlx(default)]
    pub grants: Option<sqlx::types::Json<Vec<Grant>>>,
}
impl Job {
    /// Another app posted the message, such as an alert. Nobody asked for
    /// this run, so it may look things up and never change anything.
    pub(crate) fn automated(&self) -> bool {
        app_id(&self.actor)
    }
    /// No person is behind this run who could be asked or could approve.
    pub(crate) fn unattended(&self) -> bool {
        self.scheduled || self.watch_parent.is_some() || self.automated()
    }
    pub(crate) fn pinned_grants(&self) -> &[Grant] {
        self.grants
            .as_ref()
            .map(|g| g.0.as_slice())
            .unwrap_or_default()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub ts: String,
    pub reply_ts: String,
    pub actor: String,
    pub question: String,
    pub answer: String,
    /// What the turn read from connected apps, as Rig messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<rig_agent::completion::Message>,
    /// What only `actor` saw, such as the follow-up under an approval card.
    /// It joins the answer when they ask again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) private: Option<String>,
}

impl Turn {
    pub(crate) fn seen_by(mut self, actor: Option<&str>) -> Self {
        if let Some(text) = self.private.take()
            && actor == Some(self.actor.as_str())
        {
            self.answer.push('\n');
            self.answer.push_str(&text);
        }
        self
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    #[serde(default, skip_serializing)]
    pub context_length: Option<usize>,
    #[serde(default, skip_serializing)]
    pub max_completion: Option<u64>,
    pub id: String,
    pub name: String,
    pub tools: bool,
    pub chat: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub id: String,
    pub title: String,
    pub count: u64,
    pub url: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub issues: Vec<Issue>,
    pub minutes: u32,
    pub from: String,
    pub to: String,
}
#[async_trait::async_trait]
pub trait Slack: Send + Sync {
    async fn thread(&self, job: &Job) -> Option<crate::slack::Thread>;
    async fn expanded_thread(&self, job: &Job) -> Option<crate::slack::Thread> {
        self.thread(job).await
    }
    /// Deliver a notification only to the named, already verified member.
    async fn paws_notice(&self, _user: &str, _text: &str) -> Delivery {
        Delivery::Rejected
    }
    /// Post the visible line of a waiting thread, or change the one at `ts`.
    async fn waiting_line(&self, job: &Job, ts: Option<&str>, text: &str) -> Option<String>;
    async fn personal_reply(&self, channel: &str, text: &str) -> anyhow::Result<()>;
    async fn invite(&self, channel: &str, url: &str) -> anyhow::Result<()>;
    async fn recent(&self, channel: &str, query: &str) -> anyhow::Result<serde_json::Value>;
    /// Upload without sharing. The file only appears through a later post.
    async fn upload_private(
        &self,
        name: &str,
        title: &str,
        data: Vec<u8>,
    ) -> Result<String, FileError>;
    /// Send a file to the user's direct message with the bot.
    async fn send_private(&self, user: &str, name: &str, data: Vec<u8>) -> Result<(), FileError>;
    /// Upload bytes without completing or sharing the file.
    async fn stage_file(&self, name: &str, data: Vec<u8>) -> Result<String, FileError>;
    /// Complete an upload once, after rechecking the thread's audience.
    async fn share_file(
        &self,
        target: FileTarget<'_>,
        name: &str,
        id: &str,
    ) -> Result<(), FileError>;
    async fn post_visual(&self, job: &Job, visual: &VisualPost) -> Delivery;
    async fn login_prompt(&self, job: &Job, text: &str, _ticket: uuid::Uuid) -> anyhow::Result<()> {
        self.ephemeral(&job.channel, &job.actor, Some(&job.root), text)
            .await
    }
    /// Ask the requester, and nobody else, in the thread.
    async fn choice_prompt(&self, _job: &Job, _blocks: &serde_json::Value) -> Delivery {
        Delivery::Rejected
    }
    async fn ephemeral(
        &self,
        channel: &str,
        user: &str,
        thread: Option<&str>,
        text: &str,
    ) -> anyhow::Result<()>;
    async fn verify(&self) -> anyhow::Result<()>;
    async fn verify_socket(&self) -> anyhow::Result<()>;
    /// Ask Slack about a member now. Every check that lets someone change,
    /// approve, sign in or run a request uses this.
    async fn member(&self, id: &str) -> anyhow::Result<Member>;
    async fn direct_prompt(
        &self,
        _user: &str,
        _blocks: &serde_json::Value,
    ) -> Option<(String, String)> {
        None
    }
    /// A member Slack reported as eligible at most 30 seconds ago, or else a
    /// live lookup. Only for dashboard requests that read and change nothing.
    async fn recent_member(&self, id: &str) -> anyhow::Result<Member> {
        self.member(id).await
    }
    async fn channel(&self, id: &str, actor: Option<&str>) -> anyhow::Result<Channel>; // verify actor channel membership too if Some
    async fn channels(&self) -> anyhow::Result<Vec<Channel>>;
    /// True if Slack added the reaction, false if it was already present.
    async fn acknowledge(&self, job: &Job) -> anyhow::Result<bool>;
    /// Add an emoji to a message of the job's channel. The error is safe to
    /// show to the model.
    async fn react(&self, job: &Job, ts: &str, emoji: &str) -> Result<(), &'static str>;
    /// Remove only this bot's own receipt reaction for a cancelled message.
    async fn withdraw_acknowledgement(&self, _job: &Job) -> anyhow::Result<()> {
        Ok(())
    }
    async fn working(&self, job: &Job, status: &str) -> anyhow::Result<()>;
    /// Last observed missing scope on this installation's Slack status calls.
    fn working_scope_missing(&self) -> bool {
        false
    }
    /// Native Slack agent-session lifecycle state: processing, suspended or active.
    async fn agent_status(&self, job: &Job, status: &str) -> anyhow::Result<()> {
        self.working(
            job,
            if status == "active" {
                ""
            } else if status == "suspended" {
                "is waiting…"
            } else {
                "is working…"
            },
        )
        .await
    }
    /// Post the one editable plan message for a run. The body is already
    /// renderer-built and contains no provider or approval data.
    async fn plan_post(&self, _body: &serde_json::Value) -> Delivery {
        Delivery::Rejected
    }
    /// Edit the existing plan message at its recorded timestamp.
    async fn plan_update(&self, body: &serde_json::Value) -> EditDelivery {
        self.update(body).await
    }
    async fn replace_login(&self, hook: &str, status: &str) -> bool;
    async fn update_private(
        &self,
        body: &serde_json::Value,
        hook: Option<&str>,
        progress: bool,
    ) -> EditDelivery;
    async fn update(&self, body: &serde_json::Value) -> EditDelivery;
    async fn post(&self, job: &Job, text: &str) -> Delivery;
    async fn reconcile(&self, job: &Job) -> anyhow::Result<Option<String>>; // Some(reply_ts) or leave uncertain
}

#[derive(Clone, Copy)]
pub struct ModelBudget {
    pub context: Option<usize>,
    pub output: Option<u64>,
    pub price_nanos: Option<[u64; 2]>,
    /// The model accepts `tool_choice`, so a request can forbid its tools.
    pub tool_choice: bool,
    pub vision: bool,
}

/// An image model an admin may pick: it declares PNG output and a square
/// picture, so one fixed request fits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageModel {
    pub id: String,
    pub name: String,
}

/// The one provider route an image request is pinned to, with the listed
/// price of one picture on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRoute {
    /// The provider's slug, as the model's endpoint list names it.
    pub provider: String,
    /// Listed price of one request in micro-USD, rounded up.
    pub micro_usd: u64,
    /// Whether the route takes the fixed 1K resolution tier.
    pub resolution: bool,
}

/// One image request. Everything but the prompt is fixed by the host.
pub struct ImageRequest<'a> {
    pub model: &'a str,
    pub route: &'a ImageRoute,
    pub prompt: &'a str,
    pub timeout: std::time::Duration,
}

/// The provider's answer: the decoded picture and what it says it charged.
pub struct ImageMade {
    pub png: Vec<u8>,
    pub cost_micro_usd: Option<u64>,
}

#[async_trait::async_trait]
pub trait Providers: Send + Sync {
    async fn query(
        &self,
        key: &str,
        w: &Workspace,
        action: &crate::tools::Action,
        commit: Option<&serde_json::Value>,
    ) -> anyhow::Result<crate::providers::apps::Summary>;
    async fn model_limits(
        &self,
        _key: &str,
        _model: &str,
    ) -> anyhow::Result<(Option<usize>, Option<u64>)> {
        Ok((None, None))
    }
    /// The optional pair is the exact model's prompt/output ceilings in nano-USD per token.
    async fn model_budget(&self, key: &str, model: &str) -> anyhow::Result<ModelBudget> {
        let (context, output) = self.model_limits(key, model).await?;
        Ok(ModelBudget {
            context,
            output,
            price_nanos: None,
            tool_choice: true,
            vision: false,
        })
    }
    /// Fresh authorization for private image input on this exact route.
    async fn vision_allowed(&self, _key: &str, _model: &str, _prices: [u64; 2]) -> bool {
        false
    }
    async fn models(&self, key: &str) -> anyhow::Result<Vec<Model>>;
    async fn test_smart(&self, key: &str, model: &Model) -> anyhow::Result<()>;
    async fn test_model(&self, key: &str, model: &Model) -> anyhow::Result<()>;
    async fn discover_binding(
        &self,
        plugin: &str,
        jwt: &str,
        resource: &str,
    ) -> anyhow::Result<u64>;
    async fn oauth_token(
        &self,
        plugin: &str,
        form: &[(&str, &str)],
    ) -> anyhow::Result<serde_json::Value>;
    async fn read_external(
        &self,
        key: &str,
        target: &crate::providers::apps::Target,
        id: Option<&str>,
    ) -> anyhow::Result<crate::providers::apps::Summary>;
    async fn chat(
        &self,
        key: &str,
        request: &serde_json::Value,
    ) -> anyhow::Result<serde_json::Value>;
    async fn embed(
        &self,
        _key: &str,
        _request: &serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("embeddings unavailable")
    }
    /// Image models this key can pick. Reads the catalog and costs nothing.
    async fn image_models(&self, _key: &str) -> anyhow::Result<Vec<ImageModel>> {
        anyhow::bail!("image generation unsupported")
    }
    /// The cheapest route of `model` whose listed price can be worked out
    /// before a request, for a prompt of at most `prompt_bytes`. Costs nothing.
    async fn image_route(
        &self,
        _key: &str,
        _model: &str,
        _prompt_bytes: usize,
    ) -> anyhow::Result<ImageRoute> {
        anyhow::bail!("image generation unsupported")
    }
    /// One paid image request. Never retried.
    async fn image(&self, _key: &str, _request: &ImageRequest<'_>) -> anyhow::Result<ImageMade> {
        anyhow::bail!("image generation unsupported")
    }
}
