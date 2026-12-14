use super::*;
pub(super) const SENTRY_TOOL: &str = "sentry_issues";

#[derive(Deserialize, rig::schemars::JsonSchema)]
#[schemars(crate = "rig::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct Lookup {
    #[schemars(range(min = 1, max = 60))]
    minutes: u32,
}

pub(super) struct SentryIssues<F> {
    pub(super) lookup: F,
    pub(super) evidence: Arc<OnceLock<Evidence>>,
    pub(super) failure: Arc<OnceLock<Failure>>,
}

impl<F, T> SentryIssues<F>
where
    F: Fn(u32) -> T,
    T: Future<Output = Result<Evidence, Failure>>,
{
    pub(super) async fn read(&self, minutes: u32) -> Result<String, Failure> {
        if !(1..=60).contains(&minutes) || self.evidence.get().is_some() {
            return Err(Failure::Model);
        }
        let data = (self.lookup)(minutes).await.inspect_err(|e| {
            let _ = self.failure.set(*e);
        })?;
        // Only approved fields go to the model. Keep canonical links for Slack.
        let issues: Vec<_> = data
            .issues
            .iter()
            .map(|i| json!({"id": i.id, "title": i.title, "count": i.count}))
            .collect();
        let summary = json!({
            "source": SENTRY_TOOL, "minutes": data.minutes,
            "from": data.from, "to": data.to, "issues": issues,
        });
        self.evidence.set(data).map_err(|_| Failure::Model)?;
        Ok(summary.to_string())
    }
}

impl<F, T> Tool for SentryIssues<F>
where
    F: Fn(u32) -> T + Send + Sync,
    T: Future<Output = Result<Evidence, Failure>> + Send,
{
    const NAME: &'static str = SENTRY_TOOL;
    type Args = Lookup;
    type Output = ToolOutput;
    type Error = Failure;

    fn description(&self) -> String {
        "Read up to five Sentry issue summaries from this channel's approved project and environment, over the last 1 to 60 minutes.".into()
    }

    fn parameters(&self) -> Value {
        let mut schema = rig::schemars::schema_for!(Lookup);
        schema.remove("$schema");
        schema.remove("title");
        schema.to_value()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }

    async fn call(&self, _: &mut ToolContext, args: Lookup) -> Result<ToolOutput, Failure> {
        self.read(args.minutes).await.map(ToolOutput::text)
    }
}
