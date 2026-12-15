//! Host bindings for the Datadog plugin's declared tools. Names, prose and
//! schemas come from `plugins/datadog/tools.ts`. Each operation here parses
//! raw arguments with the host's own types and rules. The regional site, both
//! keys, tags, time window and channel policy stay in the provider and worker.
use super::plugin::{Binding, Call};
use crate::tools::{Action, Metric, MonitorSearch, Telemetry};
use serde::Deserialize;

/// The alert lookup takes no arguments and never a monitor ID.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertArgs {}

fn action<A: serde::de::DeserializeOwned>(raw: &str, wrap: fn(A) -> Action) -> Option<Call> {
    serde_json::from_str::<A>(raw)
        .ok()
        .map(wrap)
        .filter(Action::valid)
        .map(Call::Action)
}

/// The reviewed host operation behind a `datadog/<operation>` binding.
/// `alerts` runs the fixed connection summary, so it can never turn into a
/// monitor search on any worker or replay. The others run one checked action.
pub(super) fn binding(key: &str) -> Option<Binding> {
    let parse: fn(&str, &str) -> Option<Call> = match key {
        "datadog/alerts" => |_, raw| {
            serde_json::from_str::<AlertArgs>(raw)
                .ok()
                .map(|_| Call::Lookup(None))
        },
        "datadog/monitors" => |_, raw| action::<MonitorSearch>(raw, Action::Monitors),
        "datadog/logs" => |_, raw| action::<Telemetry>(raw, Action::Logs),
        "datadog/metrics" => |_, raw| action::<Metric>(raw, Action::Metrics),
        "datadog/traces" => |_, raw| action::<Telemetry>(raw, Action::Traces),
        _ => return None,
    };
    Some(Binding {
        gate: "datadog",
        parse,
    })
}
