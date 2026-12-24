//! Synthetic data for the model connection test. No network or grant.
use super::plugin::{Binding, Call};
use super::*;
use std::pin::Pin;
pub(super) const NAME: &str = "probe_connection";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    minutes: u32,
}

pub(super) fn binding() -> Binding {
    Binding {
        gate: "probe",
        parse: |raw| {
            serde_json::from_str::<Lookup>(raw)
                .ok()
                .filter(|a| (1..=60).contains(&a.minutes))
                .map(|a| Call::Recent(a.minutes))
        },
    }
}

type Fetch =
    dyn Fn(u32) -> Pin<Box<dyn Future<Output = Result<Evidence, Failure>> + Send>> + Send + Sync;

/// Runs the scoped lookup and keeps the verified evidence for Slack citations.
pub(super) struct Recent {
    lookup: Box<Fetch>,
    pub(super) notes: Shared,
    pub(super) failure: Arc<OnceLock<Failure>>,
}

impl Recent {
    pub(super) fn new<F, T>(lookup: F, notes: Shared, failure: Arc<OnceLock<Failure>>) -> Self
    where
        F: Fn(u32) -> T + Send + Sync + 'static,
        T: Future<Output = Result<Evidence, Failure>> + Send + 'static,
    {
        Self {
            lookup: Box::new(move |minutes| Box::pin(lookup(minutes))),
            notes,
            failure,
        }
    }

    pub(super) async fn read(&self, minutes: u32) -> Result<String, Failure> {
        if !(1..=60).contains(&minutes) {
            let _ = self.failure.set(Failure::Model);
            return Err(Failure::Model);
        }
        let data = (self.lookup)(minutes).await.inspect_err(|e| {
            let _ = self.failure.set(*e);
        })?;
        // Only approved fields go to the model. Keep canonical links for Slack.
        let mut notes = self.notes.lock().unwrap();
        let issues: Vec<_> = data
            .issues
            .iter()
            .map(|i| json!({"id": i.id, "title": i.title, "count": i.count, "evidence_id": notes.register(i.url.clone())}))
            .collect();
        let summary = json!({
            "source": NAME, "minutes": data.minutes,
            "from": data.from, "to": data.to, "issues": issues,
        });
        notes.evidence.push(data);
        Ok(summary.to_string())
    }
}
