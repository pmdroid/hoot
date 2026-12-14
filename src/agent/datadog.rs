use super::apps::Read;
use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MonitorArgs {}
pub(super) struct Datadog(pub(super) Read);
impl Tool for Datadog {
    const NAME: &'static str = "datadog_monitors";
    type Args = MonitorArgs;
    type Error = Failure;
    type Output = ToolOutput;
    fn description(&self) -> String {
        "Check for currently alerting Datadog monitors across the connected site.".into()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{},"additionalProperties":false})
    }
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    async fn call(&self, _: &mut ToolContext, _: MonitorArgs) -> Result<ToolOutput, Failure> {
        self.0.execute(None).await
    }
}
