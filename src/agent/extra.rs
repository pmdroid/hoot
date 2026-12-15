use super::plugin::{Binding, Call};
use super::*;
use crate::{App, Job, tools::*, worker};

/// Run state shared by every host-executed tool, legacy or SDK-declared.
#[derive(Clone)]
pub(super) struct Context {
    pub(super) scope: Arc<(App, Job)>,
    pub(super) notes: Shared,
    pub(super) failure: Arc<OnceLock<Failure>>,
    /// The fixed-channel Sentry lookup for this run.
    pub(super) recent: Arc<super::sentry::Recent>,
}

impl Context {
    pub(super) async fn invoke(&self, action: Action) -> Result<ToolOutput, Failure> {
        if self.failure.get().is_some() || !action.valid() {
            return Err(Failure::Model);
        }
        let (app, job) = &*self.scope;
        let result = match &action {
            Action::AgentStart(start) => crate::agents::prepare(app, job, start).await,
            Action::AgentStatus(status) => crate::agents::status(app, job, status).await,
            _ if action.provider() == "local" => {
                crate::actions::local(app, job, &action, &self.notes).await
            }
            _ => worker::query(app, job, &action, None).await,
        };
        let summary = match result {
            Ok(s) => s,
            Err(Failure::App(provider)) => {
                self.notes.lock().unwrap().unavailable.push(provider);
                return Ok(ToolOutput::text(
                    json!({
                        "provider":provider,
                        "operation_failed":true,
                        "reason":"provider_failed",
                        "scope":"Only this operation failed. Keep verified findings and explain any material gap inline."
                    }).to_string(),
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
            Action::Create(_)
                | Action::GetProject(_)
                | Action::Search(_)
                | Action::Behavior(_)
                | Action::AgentStart(_)
        ) && let Some(question) = summary.data["clarification"].as_str()
        {
            notes.clarification = Some(question.to_owned());
            return Ok(ToolOutput::text(summary.data.to_string()));
        }
        if action.preview() {
            if notes.visual.is_some() {
                return Ok(ToolOutput::text(
                    "This message already posts a visual. Ask the person to request this change in a new message.",
                ));
            }
            if notes.draft.is_some() {
                return Err(Failure::Model);
            }
            notes.draft = Some((action, summary.data));
            return Ok(ToolOutput::text(
                "Draft only. Hoot will show the exact preview. No change has been applied.",
            ));
        }
        Ok(ToolOutput::text(notes.summary(summary)))
    }
}

// Registration, plugin bindings and strict validation share the same argument
// types. Each row binds an advertised name to one reviewed Action, its host
// gate and, for provider tools, the "<provider>/<operation>" a manifest may
// bind to. Host-owned rows have no binding. A row without a description has
// no Rig definition here: its provider declares the tool in
// `plugins/<id>/tools.ts`, and the row keeps only the host checks. Rig owns dispatch.
macro_rules! tools{
    ($($name:literal,$variant:ident,$args:ty,$gate:ident,$bind:literal$(,$desc:literal,$example:tt)?;)*)=>{
        pub(super) fn parse(name:&str,raw:&str)->Option<Action>{
            match name{
                $($name=>serde_json::from_str::<$args>(raw).ok().map(Action::$variant).filter(Action::valid),)*
                _=>None
            }
        }
        /// The reviewed host operation behind a manifest binding.
        pub(super) fn binding(key:&str)->Option<Binding>{
            $(if !$bind.is_empty() && key==$bind{
                return Some(Binding{
                    gate:stringify!($gate),
                    parse:|_,raw|serde_json::from_str::<$args>(raw).ok().map(Action::$variant).filter(Action::valid).map(Call::Action),
                });
            })*
            None
        }
        /// Slack, artifact, configuration and behavior tools stay host-owned.
        pub(super) fn host_owned(name:&str)->bool{
            [$(($name,$bind)),*].iter().any(|(n,b)|*n==name&&b.is_empty())
        }
        pub(super) fn register(mut builder:rig::AgentBuilder,ctx:&Context)->rig::AgentBuilder{
            $($(if $bind.is_empty(){
                struct Handler(Context);
                impl Tool for Handler{
                    const NAME:&'static str=$name;
                    type Args=$args;
                    type Output=ToolOutput;
                    type Error=Failure;
                    fn description(&self)->String{format!("{} Example arguments: {}",$desc,json!($example))}
                    fn parameters(&self)->Value{
                        let mut schema=rig::schemars::schema_for!($args);
                        schema.remove("$schema");
                        schema.remove("title");
                        // Schemars omits properties for an empty argument struct.
                        if schema.get("properties").is_none(){
                            schema.insert("properties".into(),json!({}));
                        }
                        schema.insert("examples".into(),json!([$example]));
                        schema.to_value()
                    }
                    async fn call(&self,_:&mut ToolContext,args:$args)->Result<ToolOutput,Failure>{
                        self.0.invoke(Action::$variant(args)).await
                    }
                }
                builder=builder.tool(Handler(ctx.clone()));
            })?)*
            builder
        }
    }
}
tools! {
    // GitHub names, descriptions and schemas come from plugins/github/tools.ts.
    // These rows keep only the existing host bindings until PAS-3923 moves them.
    "github_list_repositories",Repos,GhRepos,github,"github/repositories";
    "github_search_code",Code,GhSearch,github,"github/search";
    "github_read_file",ReadFile,GhFile,github,"github/contents";
    "github_list_pull_requests",Pulls,GhList,github,"github/pulls";
    "github_get_pull_request",Pull,GhNumber,github,"github/pull";
    "github_list_pull_request_files",PullFiles,GhNumber,github,"github/files";
    "github_list_checks",Checks,GhChecks,github,"github/checks";
    "github_list_issues",GhIssues,GhList,github,"github/issues";
    "github_get_issue",GhIssue,GhNumber,github,"github/issue";
    "slack_search_messages",SlackSearch,Search,always,"","Find a substring in up to 100 recent top-level messages of this channel. Returns up to ten human posts. For a one-time summary without keywords use slack_read_channel.",{"query":"release"};
    "slack_read_channel",SlackHistory,Empty,always,"","Read up to ten recent human posts in this channel once. For ongoing participation use slack_set_response_mode.",{};
    "slack_set_response_mode",Behavior,Mode,always,"","Change ongoing participation only on the current speaker’s request. For past messages use slack_read_channel. Hoot verifies permissions and handles confirmation.",{"mode":"smart"};
    "hoot_list_connections",Connections,Empty,always,"","Inspect installed apps, current model and channel response mode. For a live test or setup use hoot_manage_connection.",{};
    "hoot_manage_connection",Manage,Manage,always,"","Admin only. Test or set up one connection, or propose disconnection and pause Hoot. To see the current configuration use hoot_list_connections.",{"provider":"openrouter","operation":"test"};
    "artifact_create_html",Mockup,Html,always,"","Stage a requested diagram (steps or relationships) or mockup (screen layout). Use static boxes and text arrows. Then call artifact_render_png once.",{"html":"<div style='display:flex;gap:8px'><div style='border:1px solid'>Input</div>→<div style='border:1px solid'>Check</div></div>"};
    "artifact_render_png",Render,Empty,always,"","Render the staged artifact_create_html fragment once to a 1200x900 PNG. Hoot posts the image in this thread with Download HTML and Regenerate buttons. No approval or upload step is needed. Explain the visual in one short caption. Never repeat the HTML.",{};
    // Linear: descriptions, schemas and guidance live in plugins/linear/tools.ts.
    "linear_list_projects",Projects,Directory,linear,"linear/Projects";
    "linear_list_teams",Teams,Directory,linear,"linear/Teams";
    "linear_get_project",GetProject,Project,linear,"linear/GetProject";
    "linear_list_open_issues",OpenIssues,OpenIssues,linear,"linear/OpenIssues";
    "linear_search_issue_titles",Search,IssueSearch,linear,"linear/Search";
    "linear_create_issue",Create,Create,writer,"linear/Create";
    "linear_add_comment",Comment,Comment,writer,"linear/Comment";
    "linear_update_status",Status,Status,writer,"linear/Status";
    "linear_follow_issue",Follow,Issue,linear,"linear/Follow";
    // Sentry names, descriptions, schemas and guidance live in
    // plugins/sentry/tools.ts. These rows keep only the existing host
    // bindings until PAS-3922 moves them. The fixed-channel `sentry_list_issues`
    // lookup binds the same `sentry/issues` operation in sentry.rs.
    "sentry_list_projects",SentryProjects,SentryProjects,sentry,"sentry/projects";
    "sentry_list_environments",SentryEnvironments,SentryEnvironments,sentry,"sentry/environments";
    "sentry_list_project_issues",ProjectIssues,ProjectIssues,sentry_all,"sentry/issues";
    "sentry_get_issue",Details,Detail,sentry,"sentry/details";
    "sentry_get_stack_trace",Stack,Stack,sentry,"sentry/stack";
    "sentry_search_events",Events,Window,sentry,"sentry/events";
    "sentry_list_releases",Releases,Period,sentry,"sentry/releases";
}
