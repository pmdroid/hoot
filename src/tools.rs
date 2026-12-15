//! Typed extra operations. Only Hoot supplies the credentials and destinations.
use rig::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
macro_rules! args {
    ($name:ident { $($(#[$attr:meta])* $key:ident: $ty:ty),* $(,)? }) => {
        #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        #[schemars(crate = "rig::schemars")]
        pub struct $name {
            $($(#[$attr])* pub $key: $ty,)*
        }
    }
}
const REPO: &str = "^[A-Za-z0-9._-]{1,100}$";
const GIT_REF: &str = "^[A-Za-z0-9._-]{1,100}(/[A-Za-z0-9._-]{1,100})*$";
const WORDS: &str = "^[A-Za-z0-9 ._-]*$";
const TAG: &str = "^[A-Za-z0-9._-]{1,60}$";
const TEAM: &str = "^[A-Z0-9]{1,32}$";
const ISSUE: &str = "^[A-Z0-9]{1,32}-[1-9][0-9]*$";
const SENTRY_PROJECT: &str = "^[A-Za-z0-9-]{1,64}/[A-Za-z0-9._-]{1,64}$";
const SENTRY_ID: &str = "^[1-9][0-9]{0,19}$";

args!(Empty {});
args!(GhRepos {
    /// Defaults to 1.
    #[schemars(range(min = 1, max = 10))]
    page: Option<u32>
});
args!(GhSearch {
    /// Repository name only. Omit owner and slash. Exclude . and ..
    #[schemars(regex(pattern = REPO))]
    repo: String,
    /// Plain keywords only. No qualifiers.
    #[schemars(length(min = 1, max = 100), regex(pattern = WORDS))]
    query: String
});
args!(GhFile {
    /// Repository name only. Omit owner and slash. Exclude . and ..
    #[schemars(regex(pattern = REPO))]
    repo: String,
    /// Relative path up to 400 bytes. No traversal, backslashes or secret files.
    #[schemars(length(min = 1, max = 400))]
    path: String,
    #[schemars(range(min = 1))]
    start_line: Option<u32>,
    /// Branch or SHA without dot segments.
    #[schemars(length(min = 1, max = 200), regex(pattern = GIT_REF))]
    git_ref: Option<String>
});
args!(GhNumber {
    /// Repository name only. Omit owner and slash. Exclude . and ..
    #[schemars(regex(pattern = REPO))]
    repo: String,
    #[schemars(range(min = 1))]
    number: u32
});
args!(GhList {
    /// Repository name only. Omit owner and slash. Exclude . and ..
    #[schemars(regex(pattern = REPO))]
    repo: String,
    /// Defaults to open.
    #[schemars(extend("enum" = ["open", "closed", "all"]))]
    state: Option<String>
});
args!(GhChecks {
    /// Repository name only. Omit owner and slash. Exclude . and ..
    #[schemars(regex(pattern = REPO))]
    repo: String,
    /// Branch or SHA without dot segments.
    #[schemars(length(min = 1, max = 200), regex(pattern = GIT_REF))]
    git_ref: String
});
const MODES: [&str; 6] = ["smart", "mentions", "all", "threads", "quiet", "resume"];

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig::schemars")]
pub struct Mode {
    #[schemars(extend("enum" = MODES))]
    pub mode: String,
}
args!(Manage {
    #[schemars(extend("enum" = ["github", "linear", "datadog", "sentry", "openrouter"]))]
    provider: String,
    /// OpenRouter supports only test and setup.
    #[schemars(extend("enum" = ["test", "setup", "disconnect"]))]
    operation: String
});
args!(Html {
    /// Balanced fragment up to 2400 UTF-8 bytes, 20 levels deep. No page wrapper.
    #[schemars(length(min = 1, max = 2400))]
    html: String
});
args!(File {
    #[schemars(extend("enum" = ["html", "png"]))]
    format: String
});
args!(Search {
    /// Nonblank substring, up to 100 UTF-8 bytes.
    #[schemars(length(min = 1, max = 100))]
    query: String
});
args!(Directory {
    /// Nonblank substring, up to 100 UTF-8 bytes.
    #[schemars(length(min = 1, max = 100))]
    query: Option<String>,
    /// Copy next_cursor from the preceding page.
    #[schemars(length(min = 1, max = 512))]
    after: Option<String>
});
args!(Project {
    /// Linear project name or ID, up to 256 UTF-8 bytes.
    #[schemars(length(min = 1, max = 256))]
    project: String
});
args!(OpenIssues {
    /// Team key from linear_list_teams.
    #[schemars(regex(pattern = TEAM))]
    team: Option<String>,
    /// Copy next_cursor from the preceding page.
    #[schemars(length(min = 1, max = 512))]
    after: Option<String>
});
args!(IssueSearch {
    /// Nonblank substring, up to 100 UTF-8 bytes.
    #[schemars(length(min = 1, max = 100))]
    query: String,
    /// Linear project name or ID, up to 256 UTF-8 bytes.
    #[schemars(length(min = 1, max = 256))]
    project: Option<String>
});
args!(Create {
    /// Linear project name or ID, up to 256 UTF-8 bytes.
    #[schemars(length(min = 1, max = 256))]
    project: Option<String>,
    /// Team key from linear_list_teams.
    #[schemars(regex(pattern = TEAM))]
    team: Option<String>,
    /// Nonblank text up to 180 UTF-8 bytes.
    #[schemars(length(min = 1, max = 180))]
    title: String,
    /// Nonblank text up to 1500 UTF-8 bytes.
    #[schemars(length(min = 1, max = 1500))]
    description: Option<String>
});
args!(Comment {
    #[schemars(regex(pattern = ISSUE))]
    identifier: String,
    /// Nonblank text up to 1500 UTF-8 bytes.
    #[schemars(length(min = 1, max = 1500))]
    body: String
});
args!(Status {
    #[schemars(regex(pattern = ISSUE))]
    identifier: String,
    /// Nonblank text up to 80 UTF-8 bytes.
    #[schemars(length(min = 1, max = 80))]
    status: String
});
args!(Issue {
    #[schemars(regex(pattern = ISSUE))]
    identifier: String
});
args!(SentryProjects {
    /// Nonblank substring, up to 130 UTF-8 bytes.
    #[schemars(length(min = 1, max = 130))]
    query: Option<String>,
    /// Copy next_cursor from the preceding page.
    #[schemars(length(min = 1, max = 32))]
    after: Option<String>
});
args!(SentryEnvironments {
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: String
});
args!(ProjectIssues {
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: String,
    /// Exact environment from sentry_list_environments.
    #[schemars(regex(pattern = "^[A-Za-z0-9._-]{1,64}$"))]
    environment: String,
    #[schemars(range(min = 1, max = 60))]
    minutes: u32
});
args!(Window {
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: Option<String>,
    /// Exact environment from sentry_list_environments.
    #[schemars(regex(pattern = "^[A-Za-z0-9._-]{1,64}$"))]
    environment: Option<String>,
    #[schemars(range(min = 1, max = 1440))]
    minutes: u32,
    /// Plain keywords or an empty string for all.
    #[schemars(length(max = 100), regex(pattern = WORDS))]
    query: String
});
args!(MonitorSearch {
    /// Plain keywords or an empty string for all.
    #[schemars(length(max = 100), regex(pattern = WORDS))]
    query: Option<String>
});
args!(Telemetry {
    #[schemars(range(min = 1, max = 1440))]
    minutes: u32,
    /// Plain keywords or an empty string for all.
    #[schemars(length(max = 100), regex(pattern = WORDS))]
    query: String,
    #[schemars(regex(pattern = TAG))]
    service: Option<String>,
    #[schemars(regex(pattern = TAG))]
    environment: Option<String>
});
args!(Metric {
    #[schemars(regex(pattern = TAG))]
    service: Option<String>,
    #[schemars(regex(pattern = TAG))]
    environment: Option<String>,
    #[schemars(range(min = 1, max = 1440))]
    minutes: u32,
    #[schemars(regex(pattern = "^[A-Za-z0-9._]{1,100}$"))]
    metric: String,
    #[schemars(extend("enum" = ["avg", "sum", "min", "max"]))]
    aggregation: String
});
args!(Detail {
    #[schemars(regex(pattern = SENTRY_ID))]
    issue_id: String,
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: Option<String>,
    /// Exact environment from sentry_list_environments.
    #[schemars(regex(pattern = "^[A-Za-z0-9._-]{1,64}$"))]
    environment: Option<String>
});
args!(Stack {
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: Option<String>,
    /// Exact environment from sentry_list_environments.
    #[schemars(regex(pattern = "^[A-Za-z0-9._-]{1,64}$"))]
    environment: Option<String>,
    #[schemars(regex(pattern = SENTRY_ID))]
    issue_id: String,
    #[schemars(regex(pattern = "^[a-fA-F0-9]{32}$"))]
    event_id: String
});
args!(Period {
    #[schemars(range(min = 1, max = 43200))]
    minutes: u32,
    /// Exact org/project from sentry_list_projects.
    #[schemars(regex(pattern = SENTRY_PROJECT))]
    project: Option<String>
});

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
    Behavior(Mode),
    Connections(Empty),
    Manage(Manage),
    Mockup(Html),
    Render(Empty),
    Upload(File),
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
            | Self::SlackHistory(_)
            | Self::Behavior(_)
            | Self::Connections(_)
            | Self::Manage(_)
            | Self::Mockup(_)
            | Self::Render(_)
            | Self::Upload(_) => "local",
            _ => "linear",
        }
    }
    pub fn writes(&self) -> bool {
        matches!(self, Self::Create(_) | Self::Comment(_) | Self::Status(_))
    }
    pub fn preview(&self) -> bool {
        matches!(self,Self::Manage(m) if m.operation=="disconnect")
            || self.writes()
            || matches!(self, Self::Follow(_) | Self::Behavior(_) | Self::Upload(_))
    }
    pub fn valid(&self) -> bool {
        self.validate().is_ok()
    }
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let text = |v: &str, max: usize| {
            !v.trim().is_empty()
                && v.len() <= max
                && !v.chars().any(|c| c.is_control() && c != '\n')
        };
        let key = |s: &str| {
            crate::providers::linear::issue_key(s)
                .map(drop)
                .map_err(|_| "invalid_issue_key")
        };
        let repo = |s: &str| {
            crate::providers::github::repo(s)
                .then_some(())
                .ok_or("invalid_repo")
        };
        let minutes = |n, max| {
            (1..=max)
                .contains(&n)
                .then_some(())
                .ok_or("invalid_minutes")
        };
        let query = |s: &str| words(s).then_some(()).ok_or("invalid_query");
        // Check syntax here. The provider still verifies the live approved scope.
        let sentry_scope = |project: Option<&str>, environment: Option<&str>| {
            (project.is_none_or(|s| crate::providers::sentry::project_parts(s).is_ok())
                && environment
                    .is_none_or(|s| s != "None" && crate::providers::sentry::valid_segment(s)))
            .then_some(())
            .ok_or("invalid_sentry_scope")
        };
        let id = |s: &str| s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s);
        match self {
            Self::Repos(a) => (1..=10).contains(&a.page.unwrap_or(1)),
            Self::Pulls(a) | Self::GhIssues(a) => {
                repo(&a.repo)?;
                matches!(a.state.as_deref(), None | Some("open" | "closed" | "all"))
            }
            Self::Pull(a) | Self::PullFiles(a) | Self::GhIssue(a) => {
                repo(&a.repo)?;
                a.number > 0
            }
            Self::Code(a) => {
                repo(&a.repo)?;
                query(&a.query)?;
                !a.query.trim().is_empty()
            }
            Self::ReadFile(a) => {
                repo(&a.repo)?;
                crate::providers::github::path(&a.path)
                    && a.git_ref
                        .as_deref()
                        .is_none_or(crate::providers::github::git_ref)
                    && a.start_line.unwrap_or(1) > 0
            }
            Self::Checks(a) => {
                repo(&a.repo)?;
                crate::providers::github::git_ref(&a.git_ref)
            }
            Self::Create(a) => {
                a.team
                    .as_ref()
                    .is_none_or(|team| key(&format!("{team}-1")).is_ok())
                    && a.project.as_deref().is_none_or(|p| text(p, 256))
                    && text(&a.title, 180)
                    && a.description.as_deref().is_none_or(|d| text(d, 1500))
            }
            Self::Comment(a) => {
                key(&a.identifier)?;
                text(&a.body, 1500)
            }
            Self::Status(a) => {
                key(&a.identifier)?;
                text(&a.status, 80)
            }
            Self::Follow(a) => return key(&a.identifier),
            Self::Connections(_) | Self::Render(_) | Self::SlackHistory(_) => true,
            Self::Upload(f) => matches!(f.format.as_str(), "html" | "png"),
            Self::Mockup(h) => return crate::artifacts::normalize(&h.html).map(drop),
            Self::Behavior(m) => MODES.contains(&m.mode.as_str()),
            Self::Manage(m) => {
                matches!(
                    m.provider.as_str(),
                    "sentry" | "datadog" | "linear" | "github" | "openrouter"
                ) && (matches!(m.operation.as_str(), "test" | "setup")
                    || (m.operation == "disconnect" && m.provider != "openrouter"))
            }
            Self::SlackSearch(a) => text(&a.query, 100),
            Self::Search(a) => {
                text(&a.query, 100) && a.project.as_deref().is_none_or(|p| text(p, 256))
            }
            Self::GetProject(a) => text(&a.project, 256),
            Self::Monitors(m) => m.query.as_deref().is_none_or(words),
            Self::Logs(a) | Self::Traces(a) => {
                minutes(a.minutes, 1440)?;
                query(&a.query)?;
                tag(&a.service) && tag(&a.environment)
            }
            Self::Events(a) => {
                sentry_scope(a.project.as_deref(), a.environment.as_deref())?;
                minutes(a.minutes, 1440)?;
                return query(&a.query);
            }
            Self::Metrics(a) => {
                minutes(a.minutes, 1440)?;
                tag(&a.service)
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
            Self::SentryEnvironments(a) => return sentry_scope(Some(&a.project), None),
            Self::ProjectIssues(a) => {
                minutes(a.minutes, 60)?;
                return sentry_scope(Some(&a.project), Some(&a.environment));
            }
            Self::Details(a) => {
                sentry_scope(a.project.as_deref(), a.environment.as_deref())?;
                id(&a.issue_id)
            }
            Self::Stack(a) => {
                sentry_scope(a.project.as_deref(), a.environment.as_deref())?;
                id(&a.issue_id)
                    && a.event_id.len() == 32
                    && a.event_id.bytes().all(|c| c.is_ascii_hexdigit())
            }
            Self::Releases(a) => {
                sentry_scope(a.project.as_deref(), None)?;
                return minutes(a.minutes, 43200);
            }
            Self::OpenIssues(d) => {
                d.team
                    .as_ref()
                    .is_none_or(|team| key(&format!("{team}-1")).is_ok())
                    && d.after.as_deref().is_none_or(|s| text(s, 512))
            }
            Self::Projects(d) | Self::Teams(d) => {
                d.query.as_deref().is_none_or(|q| text(q, 100))
                    && d.after.as_deref().is_none_or(|s| text(s, 512))
            }
        }
        .then_some(())
        .ok_or("invalid_value")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::schemars::schema_for;
    use serde_json::json;

    #[test]
    fn schemas_advertise_the_runtime_limits() {
        let code = schema_for!(GhSearch).to_value();
        assert_eq!(code["properties"]["repo"]["pattern"], REPO);
        assert_eq!(code["properties"]["query"]["pattern"], WORDS);
        assert_eq!(code["properties"]["query"]["maxLength"], 100);
        assert_eq!(
            schema_for!(Comment).to_value()["properties"]["identifier"]["pattern"],
            ISSUE
        );
        let create = schema_for!(Create).to_value();
        for (field, max) in [("title", 180), ("project", 256), ("description", 1500)] {
            assert_eq!(create["properties"][field]["maxLength"], max);
        }
        for (schema, max) in [
            (schema_for!(Telemetry).to_value(), 1440),
            (schema_for!(ProjectIssues).to_value(), 60),
            (schema_for!(Period).to_value(), 43200),
        ] {
            assert_eq!(schema["properties"]["minutes"]["minimum"], 1);
            assert_eq!(schema["properties"]["minutes"]["maximum"], max);
        }
        assert_eq!(
            schema_for!(File).to_value()["properties"]["format"]["enum"],
            json!(["html", "png"])
        );
    }

    #[test]
    fn common_argument_mistakes_never_pass_preflight() {
        for (name, args) in [
            (
                "sentry_get_issue",
                json!({"issue_id":"1","project":"missing-org"}),
            ),
            (
                "sentry_search_events",
                json!({"minutes":30,"query":"","environment":"../invalid"}),
            ),
            (
                "github_search_code",
                json!({"repo":"org/api","query":"timeout"}),
            ),
            (
                "github_search_code",
                json!({"repo":"api","query":"path:src"}),
            ),
            ("github_list_repositories", json!({"page":11})),
            ("linear_get_issue", json!({"identifier":"eng-01"})),
            ("linear_create_issue", json!({"title":"é".repeat(91)})),
            (
                "linear_add_comment",
                json!({"identifier":"ENG-1","body":"x".repeat(1501)}),
            ),
            ("datadog_search_traces", json!({"minutes":1441,"query":""})),
            (
                "sentry_list_project_issues",
                json!({"project":"org/api","environment":"prod","minutes":61}),
            ),
            ("slack_set_response_mode", json!({"mode":"sometimes"})),
            (
                "hoot_manage_connection",
                json!({"provider":"openrouter","operation":"disconnect"}),
            ),
            ("artifact_upload_file", json!({"format":"svg"})),
        ] {
            assert!(
                crate::agent::validate_arguments(name, &args.to_string()).is_err(),
                "{name}"
            );
        }
    }
}
