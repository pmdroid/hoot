use super::plugin::{Binding, Call};
use super::*;
use crate::{App, Job, Workspace, tools::*, worker};

/// Run state shared by every host-executed tool, legacy or SDK-declared.
#[derive(Clone)]
pub(super) struct Context {
    pub(super) scope: Arc<(App, Job)>,
    pub(super) notes: Shared,
    pub(super) failure: Arc<OnceLock<Failure>>,
}

impl Context {
    pub(super) async fn invoke(&self, action: Action) -> Result<ToolOutput, Failure> {
        if self.failure.get().is_some() || !action.valid() {
            return Err(Failure::Model);
        }
        let (app, job) = &*self.scope;
        let result = if action.provider() == "local" {
            crate::actions::local(app, job, &action, &self.notes).await
        } else {
            worker::query(app, job, &action, None).await
        };
        let summary = match result {
            Ok(s) => s,
            Err(Failure::App(provider)) => {
                self.notes.lock().unwrap().unavailable.push(provider);
                return Ok(ToolOutput::text(
                    json!({"provider":provider,"unavailable":true}).to_string(),
                ));
            }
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

// Registration, plugin bindings and strict validation share the same argument
// types. Each row binds an advertised name to one reviewed Action, its host
// gate and, for provider tools, the "<provider>/<operation>" a manifest may
// bind to. Host-owned rows have no binding. Rig owns dispatch.
macro_rules! tools{
    ($($name:literal,$variant:ident,$args:ty,$gate:ident,$bind:literal,$desc:literal;)*)=>{
        pub(super) fn valid(name:&str,raw:&str)->bool{
            match name{
                $($name=>serde_json::from_str::<$args>(raw).is_ok_and(|a|Action::$variant(a).valid()),)*
                _=>false
            }
        }
        /// The reviewed host operation behind a manifest binding.
        pub(super) fn binding(key:&str)->Option<Binding>{
            $(if !$bind.is_empty() && key==$bind{
                return Some(Binding{
                    gate:stringify!($gate),
                    parse:|raw|serde_json::from_str::<$args>(raw).ok().map(Action::$variant).filter(Action::valid).map(Call::Action),
                });
            })*
            None
        }
        /// Slack, artifact, configuration and behavior tools stay host-owned.
        pub(super) fn host_owned(name:&str)->bool{
            [$(($name,$bind)),*].iter().any(|(n,b)|*n==name&&b.is_empty())
        }
        /// Host-owned tools always. A provider's rows only while the manifest
        /// has no metadata for that provider.
        pub(super) fn register(mut builder:rig::AgentBuilder,w:&Workspace,ctx:&Context,migrated:&dyn Fn(&str)->bool)->rig::AgentBuilder{
            $(if enabled(w,stringify!($gate))&&($bind.is_empty()||!migrated($bind.split('/').next().unwrap_or_default())){
                struct Handler(Context);
                impl Tool for Handler{
                    const NAME:&'static str=$name;
                    type Args=$args;
                    type Output=ToolOutput;
                    type Error=Failure;
                    fn description(&self)->String{$desc.into()}
                    fn parameters(&self)->Value{
                        let mut schema=rig::schemars::schema_for!($args);
                        schema.remove("$schema");schema.remove("title");schema.to_value()
                    }
                    async fn call(&self,_:&mut ToolContext,args:$args)->Result<ToolOutput,Failure>{
                        self.0.invoke(Action::$variant(args)).await
                    }
                }
                builder=builder.tool(Handler(ctx.clone()));
            })*
            builder
        }
    }
}
/// Host gates a binding or a declared capability may name.
pub(super) const GATES: [&str; 6] = [
    "github",
    "linear",
    "writer",
    "datadog",
    "sentry",
    "sentry_all",
];
pub(super) fn enabled(w: &Workspace, gate: &str) -> bool {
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
    "github_list_repositories",Repos,GhRepos,github,"github/repositories","Discover accessible GitHub repositories and default branches. Page starts at 1. Use the returned repo name in GitHub tools.";
    "github_search_code",Code,GhSearch,github,"github/search","Find matching file paths in one repo on its default branch. Use plain keywords or symbols without search qualifiers.";
    "github_read_file",ReadFile,GhFile,github,"github/contents","Read a bounded text excerpt in a repo. Optional git_ref (branch or SHA) and start_line (1-based). Never request secrets.";
    "github_list_pull_requests",Pulls,GhList,github,"github/pulls","List recent GitHub pull requests in a repo. Optional state open (default), closed or all.";
    "github_get_pull_request",Pull,GhNumber,github,"github/pull","Read PR details, merge state and head SHA in a repo by number.";
    "github_pull_request_files",PullFiles,GhNumber,github,"github/files","See changed file names and change counts for a pull request.";
    "github_checks",Checks,GhChecks,github,"github/checks","Check CI runs in a repo using the PR head SHA as git_ref.";
    "github_list_issues",GhIssues,GhList,github,"github/issues","List recent GitHub issues in a repo. Optional state open (default), closed or all.";
    "github_get_issue",GhIssue,GhNumber,github,"github/issue","Read a GitHub issue by repo and issue number.";
    "slack_search_messages",SlackSearch,Search,always,"","Find a substring in the last page of up to 100 top-level messages of this channel. Returns up to 10 human posts.";
    "slack_read_channel",SlackHistory,Empty,always,"","One-time lookup of up to ten recent human posts for history questions. For ongoing reading use response_behavior.";
    "response_behavior",Behavior,Mode,always,"","Change participation on the current speaker’s request. Channel modes: smart = read all new messages and help when useful, mentions = stop following and wait for tags, all = reply to every message, threads = 30-minute follow-ups. Thread only: quiet = mute, resume = unmute. Hoot verifies permissions and handles confirmation.";
    "config_connections",Connections,Empty,always,"","List installed apps, current model and channel response mode.";
    "manage_connection",Manage,Manage,always,"","Admin operation test for a live check or setup for secure add or rotation, or disconnect to propose removal and pause Hoot. Providers github, linear, datadog, sentry or openrouter.";
    "artifact_html",Mockup,Html,always,"","Generate a static mockup fragment under 2400 bytes. Balanced div, span, p, section, main, h1, h2, h3, button, strong, ul, li only. Only attribute style with double quotes, simple CSS. No URLs, scripts or images. Then render or upload.";
    "artifact_render",Render,Empty,always,"","Render the current artifact_html to a 1200x900 PNG, then use artifact_upload.";
    "artifact_upload",Upload,File,always,"","Propose posting the generated html or rendered png file to this thread. Specify format html or png.";
    "linear_list_projects",Projects,Directory,linear,"linear/Projects","Discover visible Linear projects with IDs and teams. Optional name query. Pass next_cursor as after for more pages. State when results are partial.";
    "linear_list_teams",Teams,Directory,linear,"linear/Teams","List visible Linear teams and keys. Optional name query and after cursor.";
    "linear_get_project",GetProject,Project,linear,"linear/GetProject","Read Linear project details by exact name or discovered ID. Ask which project when multiple match.";
    "linear_list_open_issues",OpenIssues,OpenIssues,linear,"linear/OpenIssues","List open issues across visible teams or pass a team key. No project or keyword required. Includes backlog, triage and in-progress work. Use next_cursor as after to continue.";
    "linear_search_issues",Search,IssueSearch,linear,"linear/Search","Find up to ten issues by title across visible teams. Optional project name or ID.";
    "linear_create_issue",Create,Create,writer,"linear/Create","Draft a Linear issue for confirmation only on explicit request. Supply a title summarizing the user request. Description is optional. A team key alone creates an issue without a project. Include a project only when requested. Never guess. Omit unknown fields and ask the user to clarify ambiguous choices.";
    "linear_comment",Comment,Comment,writer,"linear/Comment","Draft a comment on an issue for confirmation only on explicit request.";
    "linear_update_status",Status,Status,writer,"linear/Status","Draft a workflow transition for confirmation on explicit request. Use exact status name.";
    "linear_follow_issue",Follow,Issue,linear,"linear/Follow","On request, propose following issue state and linked pull requests in this thread for 24 hours.";
    "datadog_list_monitors",Monitors,MonitorSearch,datadog,"datadog/monitors","Find monitors by simple name keywords. Omit query to list up to ten monitors.";
    "datadog_search_logs",Logs,Telemetry,datadog,"datadog/logs","Find log metadata by simple search words (empty for all), 1 to 1440 minutes.";
    "datadog_query_metrics",Metrics,Metric,datadog,"datadog/metrics","Get metric summaries. Optional service and environment tags. Use a metric name, avg/sum/min/max and 1 to 1440 minutes.";
    "datadog_traces",Traces,Telemetry,datadog,"datadog/traces","Search indexed APM spans by simple search words or trace ID, 1 to 1440 minutes. Empty query for recent spans.";
    "sentry_list_projects",SentryProjects,SentryProjects,sentry,"sentry/projects","List visible Sentry projects as org/project. Optional query filters by name. Continue using next_cursor as after. Report partial results.";
    "sentry_list_environments",SentryEnvironments,SentryEnvironments,sentry,"sentry/environments","List available Sentry environments for one discovered org/project.";
    "sentry_project_issues",ProjectIssues,ProjectIssues,sentry_all,"sentry/issues","Read up to five issue summaries from a discovered Sentry org/project and exact environment, over 1 to 60 minutes.";
    "sentry_issue_details",Details,Detail,sentry,"sentry/details","Read status, severity and occurrence metadata for a numeric Sentry issue ID.";
    "sentry_stack_trace",Stack,Stack,sentry,"sentry/stack","Read sanitized stack frames for a numeric issue ID and a 32-hex event ID from sentry_search_events.";
    "sentry_search_events",Events,Window,sentry,"sentry/events","Search error events by simple words or empty string for all, 1 to 1440 minutes. Returns event and issue IDs.";
    "sentry_releases",Releases,Period,sentry,"sentry/releases","List recent project releases created within 1 to 43200 minutes.";
}
