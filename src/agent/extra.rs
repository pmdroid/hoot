use super::*;
use crate::{App, Job, Workspace, tools::*, worker};

#[derive(Clone)]
struct Context {
    scope: Arc<(App, Job)>,
    notes: Shared,
    failure: Arc<OnceLock<Failure>>,
}

impl Context {
    async fn invoke(&self, action: Action) -> Result<ToolOutput, Failure> {
        if let Some(failure) = self.failure.get() {
            return Err(*failure);
        }
        // Invalid calls are skipped before dispatch. Fail closed if typed
        // dispatch ever disagrees with that preflight.
        action
            .validate()
            .map_err(|_| Failure::Arguments("tool request"))?;
        let (app, job) = &*self.scope;
        let result = if action.provider() == "local" {
            crate::actions::local(app, job, &action, &self.notes).await
        } else {
            worker::query(app, job, &action, None).await
        };
        let summary = match result {
            Ok(s) => s,
            Err(e) => {
                let _ = self.failure.set(e);
                return Err(e);
            }
        };
        let mut notes = self.notes.lock().unwrap();
        if matches!(
            action,
            Action::Create(_) | Action::GetProject(_) | Action::Search(_) | Action::Behavior(_)
        ) && let Some(question) = summary.data["clarification"].as_str()
        {
            notes.clarification = Some(question.to_owned());
            return Ok(ToolOutput::text(summary.data.to_string()));
        }
        if action.preview() {
            if notes.draft.is_some() {
                return Err(Failure::Model);
            }
            notes.draft = Some((action, summary.data));
            return Ok(ToolOutput::text(
                "Draft only. Hoot will show the exact preview. No change has been applied.",
            ));
        }
        if !summary.link.is_empty() {
            notes.links.push(summary.link);
        }
        Ok(ToolOutput::text(summary.data.to_string()))
    }
}

// Registration and preflight use the same argument types. Rig owns dispatch.
macro_rules! tools {
    ($($name:literal, $variant:ident, $args:ty, $gate:ident, $desc:literal;)*) => {
        pub(super) fn validate(name: &str, raw: &str) -> Result<(), &'static str> {
            match name {
                $($name => {
                    let args = serde_json::from_str::<$args>(raw).map_err(|_| "invalid_fields")?;
                    Action::$variant(args).validate()
                },)*
                _ => Err("invalid_fields"),
            }
        }

        #[test]
        fn examples_pass_preflight() {
            for (name, description) in [$(($name, $desc)),*] {
                let (_, args) = description.split_once("Example ").unwrap();
                assert_eq!(validate(name, args), Ok(()), "{name}");
            }
        }

        pub(super) fn register(
            mut builder: rig::AgentBuilder,
            w: &Workspace,
            scope: Arc<(App, Job)>,
            notes: Shared,
            failure: Arc<OnceLock<Failure>>,
        ) -> rig::AgentBuilder {
            let ctx = Context { scope, notes, failure };
            $(if enabled(w, stringify!($gate)) {
                struct Handler(Context);
                impl Tool for Handler {
                    const NAME: &'static str = $name;
                    type Args = $args;
                    type Output = ToolOutput;
                    type Error = Failure;

                    fn description(&self) -> String { $desc.into() }
                    fn parameters(&self) -> Value {
                        let mut schema = rig::schemars::schema_for!($args);
                        schema.remove("$schema");
                        schema.remove("title");
                        schema.to_value()
                    }
                    async fn call(&self, _: &mut ToolContext, args: $args) -> Result<ToolOutput, Failure> {
                        self.0.invoke(Action::$variant(args)).await
                    }
                }
                builder = builder.tool(Handler(ctx.clone()));
            })*
            builder
        }
    }
}
fn enabled(w: &Workspace, gate: &str) -> bool {
    match gate {
        "always" => true,
        "github" => !w.github_owner.is_empty(),
        "linear" => !w.linear_scope.is_empty(),
        "writer" => w.linear_writes && !w.linear_scope.is_empty(),
        "datadog" => !w.datadog_site.is_empty(),
        "sentry" => !w.project_id.is_empty(),
        "sentry_all" => w.project_id == crate::Source::ALL,
        _ => false,
    }
}
tools! {
    "github_list_repositories", Repos, GhRepos, github,
        r#"Discover accessible repositories and default branches when the name is unclear. Use the returned name for file reads. Example {"page":1}"#;
    "github_search_code", Code, GhSearch, github,
        r#"Find paths by keyword on the default branch. For known paths use github_read_file. Omit search qualifiers. Example {"repo":"api","query":"rulecheck"}"#;
    "github_read_file", ReadFile, GhFile, github,
        r#"Read a text excerpt at a known relative path. Search first if unsure. Never request secrets. Example {"repo":"api","path":"src/main.rs","start_line":1}"#;
    "github_list_pull_requests", Pulls, GhList, github,
        r#"Browse recent PRs by state. For a known number use github_get_pull_request. Example {"repo":"api","state":"open"}"#;
    "github_get_pull_request", Pull, GhNumber, github,
        r#"Get one PR's merge state and head SHA. For changed paths use github_list_pull_request_files. Example {"repo":"api","number":42}"#;
    "github_list_pull_request_files", PullFiles, GhNumber, github,
        r#"List changed paths and counts for a known PR. Read individual files for content. Example {"repo":"api","number":42}"#;
    "github_list_checks", Checks, GhChecks, github,
        r#"Inspect CI runs for a ref. For a PR use its head SHA from github_get_pull_request, never its number. Example {"repo":"api","git_ref":"main"}"#;
    "github_list_issues", GhIssues, GhList, github,
        r#"Browse recent GitHub issues by state. For PRs use github_list_pull_requests. Example {"repo":"api","state":"all"}"#;
    "github_get_issue", GhIssue, GhNumber, github,
        r#"Read one GitHub issue by number. Use linear_get_issue for a team key. Example {"repo":"api","number":17}"#;
    "slack_search_messages", SlackSearch, Search, always,
        r#"Find up to ten human posts by substring among this channel's latest 100 top-level messages. Use slack_read_channel for an unfiltered recap. Example {"query":"deploy"}"#;
    "slack_read_channel", SlackHistory, Empty, always,
        r#"Read up to ten recent human posts once for a recap. For ongoing participation use slack_set_response_mode. Example {}"#;
    "slack_set_response_mode", Behavior, Mode, always,
        r#"Change future participation only at the speaker's request. Use slack_read_channel for history. Channel modes include smart (read all, help selectively), mentions (wait for tags), all (answer every post), threads (30-minute follow-ups). Use quiet/resume to mute/unmute this thread only. Hoot handles approval. Example {"mode":"smart"}"#;
    "hoot_list_connections", Connections, Empty, always,
        r#"Show installed apps, model and channel response mode. Use hoot_manage_connection for live tests or setup. Example {}"#;
    "hoot_manage_connection", Manage, Manage, always,
        r#"On admin request, test a connection, get secure setup instructions for adding or rotating credentials, or propose disconnecting and pausing Hoot. Never accept secrets in chat. Example {"provider":"github","operation":"test"}"#;
    "artifact_create_html", Mockup, Html, always,
        r#"Create a static diagram or mockup for a requested file. For inline diagrams use a fenced text block in Slack. Use balanced div span p section main h1-h4 button strong ul ol li em pre code and br. Only inline style with simple CSS. No SVG, URLs, images or scripts. Example {"html":"<div style='display:flex;gap:8px'><div style='border:1px solid'>Input</div>→<div style='border:1px solid'>Check</div></div>"}"#;
    "artifact_render_png", Render, Empty, always,
        r#"Render the latest artifact_create_html as a 1200×900 PNG before proposing a PNG upload. Skip for HTML. Example {}"#;
    "artifact_upload_file", Upload, File, always,
        r#"Propose sharing the generated file here only on explicit request. Create HTML first and render before requesting PNG. Hoot waits for confirmation. Example {"format":"html"}"#;
    "linear_list_projects", Projects, Directory, linear,
        r#"Find project names, IDs and teams. For one exact project use linear_get_project. Report partial pages. Example {"query":"Checkout"}"#;
    "linear_list_teams", Teams, Directory, linear,
        r#"Find team keys by name before filtering work or drafting an issue. Use linear_list_projects for project names. Example {"query":"Engineering"}"#;
    "linear_get_project", GetProject, Project, linear,
        r#"Read one project by exact name or ID. List projects first for partial names and clarify ambiguous matches. Example {"project":"Checkout"}"#;
    "linear_list_open_issues", OpenIssues, OpenIssues, linear,
        r#"Browse open work including backlog, triage and in-progress issues. Omit team for all teams. Use linear_search_issue_titles for keywords. Example {"team":"ENG"}"#;
    "linear_search_issue_titles", Search, IssueSearch, linear,
        r#"Match a substring in up to ten issue titles, optionally within a project. Descriptions are excluded. For a key use linear_get_issue. Example {"query":"timeout"}"#;
    "linear_create_issue", Create, Create, writer,
        r#"Draft a new issue for confirmation only when requested. Summarize the request in title. Include project only if requested. Omit unknown fields and clarify ambiguous choices. Example {"team":"ENG","title":"Fix checkout timeout"}"#;
    "linear_add_comment", Comment, Comment, writer,
        r#"Draft a comment on an existing issue for confirmation only when requested. Use linear_update_status for transitions. Example {"identifier":"ENG-42","body":"Ready for review"}"#;
    "linear_update_status", Status, Status, writer,
        r#"Draft a status change for confirmation only when requested. Use an exact workflow state, never guess. Example {"identifier":"ENG-42","status":"Done"}"#;
    "linear_follow_issue", Follow, Issue, linear,
        r#"Propose a 24-hour watch of issue status and linked PRs in this thread only on request. For a one-time check use linear_get_issue. Example {"identifier":"ENG-42"}"#;
    "datadog_list_monitors", Monitors, MonitorSearch, datadog,
        r#"Browse up to ten monitors or filter by name. For active alerts use datadog_list_alerting_monitors. Example {"query":"checkout"}"#;
    "datadog_search_logs", Logs, Telemetry, datadog,
        r#"Find log metadata by keyword. Use datadog_search_traces for spans. Pass tags separately. Example {"query":"timeout","minutes":30,"service":"api"}"#;
    "datadog_query_metrics", Metrics, Metric, datadog,
        r#"Summarize one metric with optional service and environment filters. Omit raw query syntax. Example {"metric":"system.cpu.user","aggregation":"avg","minutes":60}"#;
    "datadog_search_traces", Traces, Telemetry, datadog,
        r#"Find indexed APM spans by keyword or hex trace ID. Use datadog_search_logs for log metadata. Example {"query":"checkout","minutes":30}"#;
    "sentry_list_projects", SentryProjects, SentryProjects, sentry,
        r#"Discover accessible org/project names and report partial pages. Use sentry_list_environments for deployment names. Example {"query":"api"}"#;
    "sentry_list_environments", SentryEnvironments, SentryEnvironments, sentry,
        r#"Find exact environment names for one discovered project before querying errors. Omit issue filters. Example {"project":"acme/api"}"#;
    "sentry_list_project_issues", ProjectIssues, ProjectIssues, sentry_all,
        r#"Read up to five issues for a discovered project and exact environment. Use sentry_search_events for individual events. Example {"project":"acme/api","environment":"prod","minutes":30}"#;
    "sentry_get_issue", Details, Detail, sentry,
        r#"Get status, severity and occurrences for a known numeric issue ID. Search events first for unknown IDs. Example {"issue_id":"123"}"#;
    "sentry_get_stack_trace", Stack, Stack, sentry,
        r#"Read sanitized frames for one event. Use paired IDs from sentry_search_events, never an issue key. Example {"issue_id":"123","event_id":"0123456789abcdef0123456789abcdef"}"#;
    "sentry_search_events", Events, Window, sentry,
        r#"Find error events and paired issue/event IDs. Use an empty query for all events. For releases use sentry_list_releases. Example {"minutes":30,"query":"timeout"}"#;
    "sentry_list_releases", Releases, Period, sentry,
        r#"List recent project releases across all environments. Omit environment filters. Example {"minutes":1440}"#;
}
