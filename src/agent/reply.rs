use super::Failure;
use crate::{
    App, Job,
    messages::{self, Outcome},
};
use rig_agent::tool::{Tool, ToolContext, ToolOutput};
use rig_core::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const POST: &str = "post_message";
pub(crate) const EDIT: &str = "edit_message";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Post {
    #[schemars(length(min = 1, max = 3000))]
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    handle: String,
    #[schemars(length(min = 1, max = 3000))]
    text: String,
    #[schemars(length(min = 1, max = 300))]
    note: String,
    was: Option<String>,
}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    raw.trim_start().starts_with('{')
        && match name {
            POST => serde_json::from_str::<Post>(raw).is_ok(),
            EDIT => serde_json::from_str::<Edit>(raw).is_ok(),
            _ => false,
        }
}

fn parameters<T: JsonSchema>() -> Value {
    let mut schema = schemars::schema_for!(T);
    schema.remove("$schema");
    schema.remove("title");
    schema.to_value()
}

fn reply(outcome: anyhow::Result<Outcome>) -> Result<ToolOutput, Failure> {
    let value = match outcome.map_err(|_| Failure::Revoked)? {
        Outcome::Done(handle) => json!({"sent":true,"handle":handle}),
        Outcome::Refused(reason) => json!({"sent":false,"reason":reason}),
    };
    Ok(ToolOutput::text(value.to_string()))
}

struct PostTool(Arc<(App, Job)>);
struct EditTool(Arc<(App, Job)>);

impl Tool for PostTool {
    const NAME: &'static str = POST;
    type Args = Post;
    type Output = ToolOutput;
    type Error = Failure;
    fn description(&self) -> String {
        "Post a short message in this thread now and keep working. Use it to give an early answer or say what you found before the work is finished. Returns a handle for edit_message. Your final answer is still posted afterwards, so only add what is new there.".into()
    }
    fn parameters(&self) -> Value {
        parameters::<Post>()
    }
    async fn call(&self, _: &mut ToolContext, args: Post) -> Result<ToolOutput, Failure> {
        let (app, job) = &*self.0;
        reply(messages::post(app, job, &args.text).await)
    }
}

impl Tool for EditTool {
    const NAME: &'static str = EDIT;
    type Args = Edit;
    type Output = ToolOutput;
    type Error = Failure;
    fn description(&self) -> String {
        "Rewrite a message you posted in this run with post_message. text is the whole new message, note says briefly what changed, was optionally quotes the claim that was wrong. Hoot marks it as edited. Slack notifies no one about an edit: use it for small fixes, and post a new message instead when the correction changes what people should do.".into()
    }
    fn parameters(&self) -> Value {
        parameters::<Edit>()
    }
    async fn call(&self, _: &mut ToolContext, args: Edit) -> Result<ToolOutput, Failure> {
        let (app, job) = &*self.0;
        reply(
            messages::edit(
                app,
                job,
                &args.handle,
                &args.text,
                &args.note,
                args.was.as_deref(),
            )
            .await,
        )
    }
}

pub(super) fn register(
    builder: rig_agent::AgentBuilder,
    scope: Arc<(App, Job)>,
) -> rig_agent::AgentBuilder {
    builder.tool(PostTool(scope.clone())).tool(EditTool(scope))
}
