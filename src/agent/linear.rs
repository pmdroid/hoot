use super::apps::Read;
use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueArgs {
    pub(super) identifier: String,
}
pub(super) struct Linear(pub(super) Read);
impl Tool for Linear {
    const NAME: &'static str = "linear_issue";
    type Args = IssueArgs;
    type Error = Failure;
    type Output = ToolOutput;
    fn description(&self) -> String {
        "Look up a Linear issue title and current status by issue key, such as ENG-42, in the connected workspace.".into()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"identifier":{"type":"string","pattern":"^[A-Z0-9]{1,32}-[1-9][0-9]*$"}},"required":["identifier"],"additionalProperties":false})
    }
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    async fn call(&self, _: &mut ToolContext, args: IssueArgs) -> Result<ToolOutput, Failure> {
        self.0.execute(Some(&args.identifier)).await
    }
}
