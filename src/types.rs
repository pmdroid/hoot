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
    pub github_owner: String,
    pub datadog_site: String,
    pub pending_sources: Vec<String>,
}

impl Workspace {
    // Worker snapshots must never advertise a saved but unapproved connection.
    pub(crate) fn for_channel(mut self) -> Self {
        for provider in &self.pending_sources {
            match provider.as_str() {
                "sentry" => {
                    self.org.clear();
                    self.project.clear();
                    self.project_id.clear();
                    self.environment.clear();
                }
                "github" => self.github_owner.clear(),
                "linear" => {
                    self.linear_scope.clear();
                    self.linear_writes = false;
                    self.linear_oauth = false;
                }
                "datadog" => self.datadog_site.clear(),
                _ => unreachable!("constrained source"),
            }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Stage {
    Read,
    Send,
    Reconcile,
}
impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Send => "send",
            Self::Reconcile => "reconcile",
        }
    }
}
#[derive(Clone, sqlx::FromRow)]
pub struct Job {
    pub mention: bool,
    pub watch_parent: Option<uuid::Uuid>,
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
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub actor: String,
    pub question: String,
    pub answer: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub tools: bool,
    pub chat: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub org: String,
    pub project: String,
    pub environment: String,
    pub project_id: String,
}
// Numeric project IDs can never collide with this explicit admin-selected scope.
// Never pass the scope marker to a Sentry API endpoint.
impl Source {
    pub const ALL: &'static str = "*";
    pub fn all_projects() -> Self {
        Self {
            org: Self::ALL.into(),
            project: Self::ALL.into(),
            project_id: Self::ALL.into(),
            environment: Self::ALL.into(),
        }
    }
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
    async fn invite(&self, channel: &str, url: &str) -> anyhow::Result<()>;
    async fn recent(&self, channel: &str, query: &str) -> anyhow::Result<serde_json::Value>;
    async fn upload(&self, j: &Job, name: &str, data: Vec<u8>) -> anyhow::Result<()>;
    async fn verify(&self) -> anyhow::Result<()>;
    async fn verify_socket(&self) -> anyhow::Result<()>;
    async fn member(&self, id: &str) -> anyhow::Result<Member>;
    async fn channel(&self, id: &str, actor: Option<&str>) -> anyhow::Result<Channel>; // verify actor channel membership too if Some
    async fn channels(&self) -> anyhow::Result<Vec<Channel>>;
    async fn acknowledge(&self, job: &Job) -> anyhow::Result<()>;
    async fn working(&self, job: &Job, busy: bool) -> anyhow::Result<()>;
    async fn post(&self, job: &Job, text: &str) -> Delivery;
    async fn reconcile(&self, job: &Job) -> anyhow::Result<Option<String>>; // Some(reply_ts) or leave uncertain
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
    async fn models(&self, key: &str) -> anyhow::Result<Vec<Model>>;
    async fn test_model(&self, key: &str, model: &Model) -> anyhow::Result<()>;
    async fn sentry_choices(
        &self,
        key: &str,
        org: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<Vec<String>>;
    async fn verify_sentry(&self, key: &str, source: &Source) -> anyhow::Result<String>; // return verified project_id
    async fn issues(&self, key: &str, source: &Source, minutes: u32) -> anyhow::Result<Evidence>;
    async fn github_installation(&self, jwt: &str, login: &str) -> anyhow::Result<u64>;
    async fn github_token(&self, form: &[(&str, &str)]) -> anyhow::Result<serde_json::Value>;
    async fn linear_token(&self, form: &[(&str, &str)]) -> anyhow::Result<serde_json::Value>;
    async fn verify_datadog(&self, key: &str, site: &str) -> anyhow::Result<()>;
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
}
