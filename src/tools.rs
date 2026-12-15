//! Typed extra operations. Only Hoot supplies the credentials and destinations.
use rig::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub(crate) fn issue_key(id: &str) -> anyhow::Result<(&str, i32)> {
    use anyhow::{Context, ensure};
    let (team, n) = id.split_once('-').context("invalid identifier")?;
    let number = n.parse::<i32>()?;
    ensure!(
        (1..=32).contains(&team.len())
            && team
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && number > 0
            && number.to_string() == n,
        "invalid identifier"
    );
    Ok((team, number))
}

macro_rules! args {
    ($name:ident {$($(#[$attr:meta])* $key:ident:$ty:ty),*})=>{
        #[derive(Debug,Clone,Serialize,Deserialize,JsonSchema)]
        #[serde(deny_unknown_fields)]
        #[schemars(crate="rig::schemars")]
        pub struct $name {$($(#[$attr])* pub $key:$ty,)*}
    }
}
args!(Empty {});
args!(GhRepos {page:Option<u32>});
args!(GhSearch {
    repo: String,
    query: String
});
args!(GhFile {repo:String,path:String,start_line:Option<u32>,git_ref:Option<String>});
args!(GhNumber {
    repo: String,
    number: u32
});
args!(GhList {repo:String,state:Option<String>});
args!(GhChecks {
    repo: String,
    git_ref: String
});
const MODES: [&str; 6] = ["smart", "mentions", "all", "threads", "quiet", "resume"];

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig::schemars")]
pub struct Mode {
    /// Channel modes are smart (observe new messages and help selectively), mentions (wait for tags), all (answer every message) and threads (30-minute follow-ups). Thread-only modes are quiet (mute) and resume (unmute).
    #[schemars(extend("enum" = MODES))]
    pub mode: String,
}
const CONNECTIONS: [&str; 5] = ["sentry", "datadog", "linear", "github", "openrouter"];
const OPERATIONS: [&str; 3] = ["test", "setup", "disconnect"];
args!(Manage {
    /// Exact service ID. Use the connection list to check configured services.
    #[schemars(extend("enum" = CONNECTIONS))]
    provider: String,
    /// test checks live access, setup opens secure setup or rotation, disconnect proposes removal. OpenRouter cannot be disconnected.
    #[schemars(extend("enum" = OPERATIONS))]
    operation: String
});
args!(Html {
    /// Static fragment, 1–2400 UTF-8 bytes before and after normalization, depth up to 20. Balance div, span, p, section, main, h1-h4, button, strong, em, ul, ol, li, pre and code. Only br is void. Use quoted inline styles for simple colors, spacing, borders and typography. Classes are stripped. No functions, URLs, scripts or images.
    #[schemars(length(min = 1, max = 2400), extend("x-maxUtf8Bytes" = 2400))]
    html: String
});
args!(Search {
    /// Literal substring, 1–100 UTF-8 bytes. Reject blank text and control characters except LF.
    #[schemars(length(min = 1, max = 100), extend("x-maxUtf8Bytes" = 100))]
    query: String
});
args!(Directory {query:Option<String>,after:Option<String>});
args!(Project { project: String });
args!(OpenIssues { team:Option<String>,after:Option<String> });
args!(IssueSearch {query:String,project:Option<String>});
args!(Create {
    project:Option<String>,
    team: Option<String>,
    title: String,
    description: Option<String>
});
args!(Comment {
    identifier: String,
    body: String
});
args!(Status {
    identifier: String,
    status: String
});
args!(Issue { identifier: String });
args!(SentryProjects {query:Option<String>,after:Option<String>});
args!(SentryEnvironments { project: String });
args!(ProjectIssues {
    project: String,
    environment: String,
    minutes: u32
});
args!(Window {
    project:Option<String>,environment:Option<String>,
    minutes: u32,
    query: String
});
args!(MonitorSearch {query:Option<String>});
args!(Telemetry {minutes:u32,query:String,service:Option<String>,environment:Option<String>});
args!(Metric {
 service:Option<String>,environment:Option<String>,
    minutes: u32,
    metric: String,
    aggregation: String
});
args!(Detail { issue_id: String,project:Option<String>,environment:Option<String> });
args!(Stack {
    project:Option<String>,environment:Option<String>,
    issue_id: String,
    event_id: String
});
args!(Period { minutes: u32,project:Option<String> });

/// Version of [`Invocation`]. `packages/sdk/index.ts` exports the same value.
pub const INVOCATION_VERSION: u32 = 1;

/// One call to a manifest tool that has no Rust provider binding. Rig calls,
/// stored proposals and confirmations all carry it, and the host checks it
/// again against the compiled manifest each time it runs. Mirrors
/// `HostInvocation` in `packages/sdk/index.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub version: u32,
    pub plugin: String,
    /// Digest of the tool manifest this call was validated against.
    pub revision: String,
    /// Advertised tool name, or an approved legacy alias of it.
    pub tool: String,
    pub operation: String,
    /// The connection of the approved channel grant the call runs through.
    /// Set by the host from the live grant and checked again at every replay
    /// and confirmation. None only before the host has looked it up.
    pub connection: Option<String>,
    pub args: serde_json::Value,
    /// Host capability references, sorted.
    pub capabilities: Vec<String>,
    /// Whether the manifest declares a write. Rechecked against the manifest.
    pub writes: bool,
}

impl Invocation {
    /// Shape only. The manifest check in `agent::plugin` decides the rest.
    pub fn valid(&self) -> bool {
        let name = |s: &str| {
            (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        self.version == INVOCATION_VERSION
            && name(&self.plugin)
            && name(&self.tool)
            && name(&self.operation)
            && self.revision.len() == 64
            && self.revision.bytes().all(|b| b.is_ascii_hexdigit())
            && self.args.is_object()
            && self.connection.as_deref().is_none_or(|c| {
                (1..=64).contains(&c.len())
                    && c.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                    })
            })
            && !self.capabilities.is_empty()
            && self.capabilities.iter().all(|c| name(c))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Action {
    Repos(GhRepos),
    Code(GhSearch),
    ReadFile(GhFile),
    Pulls(GhList),
    Pull(GhNumber),
    PullFiles(GhNumber),
    Checks(GhChecks),
    GhIssues(GhList),
    GhIssue(GhNumber),
    SlackSearch(Search),
    SlackHistory(Empty),
    SlackThread(Empty),
    Behavior(Mode),
    Connections(Empty),
    Manage(Manage),
    Mockup(Html),
    Render(Empty),
    Projects(Directory),
    Teams(Directory),
    GetProject(Project),
    OpenIssues(OpenIssues),
    Search(IssueSearch),
    Create(Create),
    Comment(Comment),
    Status(Status),
    Follow(Issue),
    Monitors(MonitorSearch),
    Logs(Telemetry),
    Metrics(Metric),
    Traces(Telemetry),
    SentryProjects(SentryProjects),
    SentryEnvironments(SentryEnvironments),
    ProjectIssues(ProjectIssues),
    Details(Detail),
    Stack(Stack),
    Events(Window),
    Releases(Period),
    /// A manifest tool dispatched without a provider binding.
    Plugin(Invocation),
}
fn tag(value: &Option<String>) -> bool {
    value.as_ref().is_none_or(|s| {
        (1..=60).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}
fn words(s: &str) -> bool {
    s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
}
impl Action {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Repos(_)
            | Self::Code(_)
            | Self::ReadFile(_)
            | Self::Pulls(_)
            | Self::Pull(_)
            | Self::PullFiles(_)
            | Self::Checks(_)
            | Self::GhIssues(_)
            | Self::GhIssue(_) => "github",
            Self::Monitors(_) | Self::Logs(_) | Self::Metrics(_) | Self::Traces(_) => "datadog",
            Self::SentryProjects(_)
            | Self::SentryEnvironments(_)
            | Self::ProjectIssues(_)
            | Self::Details(_)
            | Self::Stack(_)
            | Self::Events(_)
            | Self::Releases(_) => "sentry",
            Self::SlackSearch(_)
            | Self::SlackThread(_)
            | Self::SlackHistory(_)
            | Self::Behavior(_)
            | Self::Connections(_)
            | Self::Manage(_)
            | Self::Mockup(_)
            | Self::Render(_) => "local",
            Self::Plugin(_) => "plugin",
            _ => "linear",
        }
    }
    pub fn writes(&self) -> bool {
        matches!(self, Self::Create(_) | Self::Comment(_) | Self::Status(_))
    }
    pub fn preview(&self) -> bool {
        matches!(self, Self::Plugin(i) if i.writes)
            || matches!(self,Self::Manage(m) if m.operation=="disconnect")
            || self.writes()
            || matches!(self, Self::Follow(_) | Self::Behavior(_))
    }
    pub fn valid(&self) -> bool {
        let text = |v: &str, max: usize| {
            !v.trim().is_empty()
                && v.len() <= max
                && !v.chars().any(|c| c.is_control() && c != '\n')
        };
        let key = |s: &str| crate::tools::issue_key(s).is_ok();
        let id = |s: &str| s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s);
        match self {
            Self::Repos(a) => (1..=10).contains(&a.page.unwrap_or(1)),
            Self::Pulls(a) | Self::GhIssues(a) => {
                crate::providers::github::repo(&a.repo)
                    && matches!(a.state.as_deref(), None | Some("open" | "closed" | "all"))
            }
            Self::Pull(a) | Self::PullFiles(a) | Self::GhIssue(a) => {
                crate::providers::github::repo(&a.repo) && a.number > 0
            }
            Self::Code(a) => {
                crate::providers::github::repo(&a.repo)
                    && words(&a.query)
                    && !a.query.trim().is_empty()
            }
            Self::ReadFile(a) => {
                crate::providers::github::repo(&a.repo)
                    && crate::providers::github::path(&a.path)
                    && a.git_ref
                        .as_deref()
                        .is_none_or(crate::providers::github::git_ref)
                    && a.start_line.unwrap_or(1) > 0
            }
            Self::Checks(a) => {
                crate::providers::github::repo(&a.repo)
                    && crate::providers::github::git_ref(&a.git_ref)
            }
            Self::Create(a) => {
                a.team.as_ref().is_none_or(|team| key(&format!("{team}-1")))
                    && a.project.as_deref().is_none_or(|p| text(p, 256))
                    && text(&a.title, 180)
                    && a.description.as_deref().is_none_or(|d| text(d, 1500))
            }
            Self::Comment(a) => key(&a.identifier) && text(&a.body, 1500),
            Self::Status(a) => key(&a.identifier) && text(&a.status, 80),
            Self::Follow(a) => key(&a.identifier),
            Self::Connections(_)
            | Self::Render(_)
            | Self::SlackThread(_)
            | Self::SlackHistory(_) => true,
            Self::Mockup(h) => crate::artifacts::valid(&h.html),
            Self::Behavior(m) => MODES.contains(&m.mode.as_str()),
            Self::Manage(m) => {
                CONNECTIONS.contains(&m.provider.as_str())
                    && OPERATIONS.contains(&m.operation.as_str())
                    && !(m.operation == "disconnect" && m.provider == "openrouter")
            }
            Self::SlackSearch(a) => text(&a.query, 100),
            Self::Search(a) => {
                text(&a.query, 100) && a.project.as_deref().is_none_or(|p| text(p, 256))
            }
            Self::GetProject(a) => text(&a.project, 256),
            Self::Monitors(m) => m.query.as_deref().is_none_or(words),
            Self::Logs(a) | Self::Traces(a) => {
                (1..=1440).contains(&a.minutes)
                    && words(&a.query)
                    && tag(&a.service)
                    && tag(&a.environment)
            }
            Self::Events(a) => {
                (1..=1440).contains(&a.minutes)
                    && a.query.len() <= 100
                    && a.query
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c))
            }
            Self::Metrics(a) => {
                (1..=1440).contains(&a.minutes)
                    && tag(&a.service)
                    && tag(&a.environment)
                    && text(&a.metric, 100)
                    && a.metric
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._".contains(&c))
                    && matches!(a.aggregation.as_str(), "avg" | "sum" | "max" | "min")
            }
            Self::SentryProjects(a) => {
                a.query.as_deref().is_none_or(|s| text(s, 130))
                    && a.after.as_deref().is_none_or(|s| text(s, 32))
            }
            Self::SentryEnvironments(a) => text(&a.project, 130),
            Self::ProjectIssues(a) => {
                text(&a.project, 130) && text(&a.environment, 64) && (1..=60).contains(&a.minutes)
            }
            Self::Details(a) => id(&a.issue_id),
            Self::Stack(a) => {
                id(&a.issue_id)
                    && a.event_id.len() == 32
                    && a.event_id.bytes().all(|c| c.is_ascii_hexdigit())
            }
            Self::Releases(a) => (1..=43200).contains(&a.minutes),
            Self::Plugin(i) => i.valid(),
            Self::OpenIssues(d) => {
                d.team.as_ref().is_none_or(|team| key(&format!("{team}-1")))
                    && d.after.as_deref().is_none_or(|s| text(s, 512))
            }
            Self::Projects(d) | Self::Teams(d) => {
                d.query.as_deref().is_none_or(|q| text(q, 100))
                    && d.after.as_deref().is_none_or(|s| text(s, 512))
            }
        }
    }
}
