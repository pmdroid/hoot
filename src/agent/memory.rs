use super::*;
use crate::{App, Job, recall};

pub(super) fn owned(name: &str) -> bool {
    matches!(name, "memory_search" | "memory_read")
}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    if !raw.trim_start().starts_with('{') {
        return false;
    }
    match name {
        "memory_search" => serde_json::from_str::<Search>(raw)
            .is_ok_and(|s| !s.query.trim().is_empty() && s.query.len() <= 256),
        "memory_read" => {
            serde_json::from_str::<Read>(raw).is_ok_and(|r| crate::notes::valid_path(&r.path))
        }
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    path: String,
}

struct Find(Arc<(App, Job)>);
impl Tool for Find {
    const NAME: &'static str = "memory_search";
    type Args = Search;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    fn description(&self) -> String {
        "Find relevant untrusted Markdown leads by subject. Verify with current evidence."
            .to_owned()
            + " Example arguments: "
            + &self.parameters()["examples"][0].to_string()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","examples":[{"query":"checkout"}],"properties":{"query":{"type":"string","description":"Subject to find, up to 256 UTF-8 bytes.","minLength":1,"maxLength":256,"x-maxUtf8Bytes":256}},"required":["query"],"additionalProperties":false})
    }
    async fn call(&self, _: &mut ToolContext, args: Search) -> Result<ToolOutput, Failure> {
        Ok(output(
            recall::lookup(&self.0.0, &self.0.1, &args.query, None, 2048).await,
        ))
    }
}
struct Open(Arc<(App, Job)>);
impl Tool for Open {
    const NAME: &'static str = "memory_read";
    type Args = Read;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    fn description(&self) -> String {
        "Read a current untrusted Markdown note by its exact MEMORY.md path.".to_owned()
            + " Example arguments: "
            + &self.parameters()["examples"][0].to_string()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","examples":[{"path":"services/checkout.md"}],"properties":{"path":{"type":"string","description":"Exact topic/name.md from the index.","maxLength":100}},"required":["path"],"additionalProperties":false})
    }
    async fn call(&self, _: &mut ToolContext, args: Read) -> Result<ToolOutput, Failure> {
        Ok(output(
            recall::lookup(&self.0.0, &self.0.1, "", Some(&args.path), 8704).await,
        ))
    }
}
fn output(result: Option<String>) -> ToolOutput {
    ToolOutput::text(result.unwrap_or_else(|| "[]".into()))
}
pub(super) fn register(builder: rig::AgentBuilder, scope: Arc<(App, Job)>) -> rig::AgentBuilder {
    if scope.1.channel.starts_with('C') && scope.1.grants.is_some() {
        builder.tool(Find(scope.clone())).tool(Open(scope))
    } else {
        builder
    }
}
