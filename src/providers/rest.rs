//! A bundled REST plugin may plan one named read. Rust selects the transport
//! from the authorized action and supplies the link independently of the script.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub(super) struct Read {
    source: &'static str,
    input: Value,
    pub options: Value,
}

impl Read {
    pub async fn plan(source: &'static str, operation: &str, args: Value) -> Result<Self> {
        let input = json!({"operation":operation,"args":args,"results":[]});
        let mut step = crate::plugins::run(source, input.clone()).await?;
        ensure!(
            step.as_object().is_some_and(|v| v.len() == 1)
                && step["read"]["operation"] == operation
                && step["read"]["options"].is_object(),
            "unexpected plugin request"
        );
        Ok(Self {
            source,
            input,
            options: step["read"]["options"].take(),
        })
    }

    pub fn limit(&self, max: u64) -> Result<String> {
        let n = self.options["limit"].as_u64().context("missing limit")?;
        ensure!((1..=max).contains(&n), "invalid limit");
        Ok(n.to_string())
    }

    pub async fn finish(mut self, value: Value) -> Result<Value> {
        self.input["results"] = Value::Array(vec![value]);
        let mut step = crate::plugins::run(self.source, self.input).await?;
        ensure!(
            step.as_object().is_some_and(|v| v.len() == 1)
                && step["done"]["link"] == ""
                && step["done"]["data"].is_object(),
            "invalid REST result"
        );
        Ok(step["done"]["data"].take())
    }
}
