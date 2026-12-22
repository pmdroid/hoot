//! What a requester approves. The host writes the card from the call itself
//! and binds the approval to a digest of that call. Text a plugin wrote can
//! follow as a labelled note. It never replaces or reorders the host's lines.
use crate::{App, tools::Invocation};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Fields listed per section. Any further ones are counted on the card.
const FIELDS: usize = 20;
/// Nesting shown as dotted paths. Deeper values are shown as JSON text.
const DEPTH: usize = 3;
const PATH: usize = 60;
/// The whole card stays under Slack's limit for one reply.
const CARD: usize = 9000;
const NOTE: usize = 600;
/// A request value at least this long that repeats an argument or target
/// value is shown as a reference to it. Identifiers stay written out.
const REFERENCE: usize = 48;
const FOLLOW: &str = "On approval Hoot repeats this read in this thread and posts what changed. Nothing is written to the app.";

/// Stored with the proposal as `confirm`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Bound {
    digest: String,
    /// Digest of the planned mutation of a workflow write.
    request: Option<String>,
}

struct Request {
    digest: String,
    preview: Value,
}

/// Sorted keys and no whitespace, so the digest survives a JSONB round trip.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<_> = o.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(&o[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        // PostgreSQL numerics have no negative zero.
        Value::Number(n) if n.is_f64() && n.as_f64() == Some(0.0) => out.push_str("0.0"),
        other => out.push_str(&other.to_string()),
    }
}

/// Binds an approval to one call: the app, tool, operation, manifest
/// revision, connection and arguments, the target the preview resolved and,
/// for a workflow write, the mutation planned from them.
fn digest(tool: &str, call: &Invocation, target: &Value, request: Option<&str>) -> String {
    let bound = json!({
        "version": 1, "plugin": call.plugin, "tool": tool, "operation": call.operation,
        "revision": call.revision, "connection": call.connection,
        "capabilities": call.capabilities, "writes": call.writes,
        "args": call.args, "target": target, "request": request,
    });
    let mut text = String::new();
    canonical(&bound, &mut text);
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Whether approval sends one planner-built mutation the card can be bound
/// to. A follow-up subscription writes nothing, and the staged handoff sends
/// only fixed host documents.
fn plans_mutation(app: &App, call: &Invocation) -> bool {
    // Tests without a provider endpoint replace the workflow with a fixture,
    // exactly as `worker::http::run` does.
    #[cfg(test)]
    if app.setup.endpoint.is_none() {
        return false;
    }
    app.tools.workflow(call) == Some(crate::Access::Write)
        && !crate::settings::personal_oauth::handoff::requested(call)
}

async fn mutation(app: &App, call: &Invocation, target: &Value) -> Result<Option<Request>> {
    if !plans_mutation(app, call) {
        return Ok(None);
    }
    let args = json!({"input": call.args, "target": target});
    let plan = crate::broker::graphql::draft(&call.plugin, &call.operation, args).await?;
    Ok(Some(Request {
        digest: plan.digest().to_owned(),
        preview: plan.preview(),
    }))
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// One value as card text. Invisible and control characters are made
/// visible, continuation lines are indented so a value cannot pose as
/// another field, and a long value is clipped with an explicit marker.
fn clean(text: &str, clip: usize) -> String {
    let total = text.chars().count();
    let mut out = String::new();
    for c in text.chars().take(clip) {
        match c {
            '\n' => out.push_str("\n    "),
            '\t' => out.push(' '),
            c if hidden(c) => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    if total > clip {
        out.push_str(&format!(" … [clipped: {clip} of {total} characters shown]"));
    }
    out
}

fn label(path: &str) -> String {
    clean(path, PATH).replace("\n    ", "\u{FFFD}")
}

fn leaves<'v>(path: String, v: &'v Value, depth: usize, out: &mut Vec<(String, &'v Value)>) {
    let join = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    match v {
        Value::Object(o) if !o.is_empty() && depth < DEPTH => {
            for (key, v) in o {
                leaves(join(key), v, depth + 1, out);
            }
        }
        Value::Array(items) if !items.is_empty() && depth < DEPTH => {
            for (i, v) in items.iter().enumerate() {
                leaves(format!("{path}[{i}]"), v, depth + 1, out);
            }
        }
        _ => out.push((path, v)),
    }
}

fn value(v: &Value, clip: usize) -> String {
    match v {
        Value::Null => "(empty)".into(),
        Value::String(s) if s.is_empty() => "\"\"".into(),
        Value::String(s) => clean(s, clip),
        Value::Bool(_) | Value::Number(_) => v.to_string(),
        _ => clean(&v.to_string(), clip),
    }
}

/// Long argument and target values a request may repeat, with their names.
fn references<'v>(kind: &str, v: &'v Value, out: &mut Vec<(&'v str, String)>) {
    let mut rows = Vec::new();
    leaves(String::new(), v, 0, &mut rows);
    for (path, v) in rows {
        if let Some(s) = v.as_str().filter(|s| s.chars().count() >= REFERENCE) {
            out.push((s, format!("same as {kind} {}", label(&path))));
        }
    }
}

fn fields(lines: &mut Vec<String>, v: &Value, clip: usize, repeats: &[(&str, String)]) {
    let mut rows = Vec::new();
    leaves(String::new(), v, 0, &mut rows);
    if v.as_object().is_none_or(|o| o.is_empty()) {
        lines.push("• (none)".into());
        return;
    }
    for (path, v) in rows.iter().take(FIELDS) {
        let repeat = v
            .as_str()
            .and_then(|s| repeats.iter().find(|(known, _)| *known == s));
        let text = repeat.map_or_else(|| value(v, clip), |(_, name)| name.clone());
        lines.push(format!("• {}: {text}", label(path)));
    }
    if rows.len() > FIELDS {
        lines.push(format!(
            "• … [{} more fields not shown]",
            rows.len() - FIELDS
        ));
    }
}

struct Card<'a> {
    name: &'a str,
    tool: &'a str,
    args: &'a Value,
    /// A section title and the object whose fields it lists.
    resolved: Option<(&'static str, &'a Value)>,
    /// The planned mutation of a workflow write.
    request: Option<&'a Value>,
    /// The request line the host built for a generic HTTP write.
    line: Option<&'a str>,
    remote: Vec<String>,
    effect: Option<&'static str>,
    /// Text the plugin wrote. Always last and always labelled.
    note: Option<&'a str>,
}

impl Card<'_> {
    fn render(&self, clip: usize) -> String {
        let mut lines = vec![format!("{} · {}", label(self.name), self.tool)];
        lines.push("Arguments".into());
        fields(&mut lines, self.args, clip, &[]);
        let mut repeats = Vec::new();
        references("argument", self.args, &mut repeats);
        if let Some((title, v)) = self.resolved {
            lines.push(title.into());
            fields(&mut lines, v, clip, &[]);
            references("target", v, &mut repeats);
        }
        if let Some(r) = self.request {
            lines.push(format!(
                "Request sent on approval · {} {}",
                r["method"].as_str().unwrap_or_default(),
                clean(r["url"].as_str().unwrap_or_default(), 200)
            ));
            lines.push(format!("• operation: {}", value(&r["operation"], 80)));
            fields(&mut lines, &r["body"], clip.min(240), &repeats);
        }
        if let Some(line) = self.line {
            lines.push("Request sent on approval".into());
            lines.push(format!("• {}", clean(line, clip)));
            lines.extend(self.remote.iter().cloned());
        }
        lines.extend(self.effect.map(str::to_owned));
        if let Some(note) = self.note {
            lines.push("Note from the app (not verified by Hoot)".into());
            lines.push(clean(note, NOTE.min(clip)));
        }
        lines.join("\n")
    }

    /// The fullest rendering that fits one reply.
    fn text(&self) -> String {
        let clips = [1500, 600, 240, 96];
        clips
            .iter()
            .map(|clip| self.render(*clip))
            .find(|text| text.chars().count() <= CARD)
            .unwrap_or_else(|| self.render(24))
    }
}

/// The card text for one drafted plugin write and the binding stored with
/// its proposal.
pub(super) async fn prepare(
    app: &App,
    call: &Invocation,
    target: &Value,
) -> Result<(String, Value)> {
    let (name, tool) = app.tools.identity(call).context("unknown tool")?;
    let request = mutation(app, call, target).await?;
    let mut card = Card {
        name,
        tool,
        args: &call.args,
        resolved: None,
        request: request.as_ref().map(|r| &r.preview),
        line: None,
        remote: Vec::new(),
        effect: None,
        note: None,
    };
    let mut note = None;
    if app.tools.workflow(call).is_some() {
        card.resolved = Some(("Resolved target", target));
        if app.tools.watch(call) {
            card.effect = Some(FOLLOW);
            note = super::presentation(call, target, None)
                .await
                .ok()
                .map(|p| p.text);
        }
    } else {
        let summary = target["summary"]
            .as_str()
            .context("plugin proposal summary")?;
        if app.tools.registry.get(&call.plugin).is_ok() {
            // The host built this line from the planned request. Its digest
            // is part of the target and is checked again at commit.
            card.line = Some(summary);
            for (key, title) in [("remote", "remote tool"), ("inner", "inner tool")] {
                if let Some(name) = target[key].as_str() {
                    card.remote.push(format!("• {title}: {}", clean(name, 200)));
                }
            }
        } else {
            card.resolved = Some(("Draft", &target["data"]));
            note = Some(summary.to_owned());
        }
    }
    card.note = note.as_deref();
    let request = request.as_ref().map(|r| r.digest.as_str());
    let bound = json!({"digest": digest(tool, call, target, request), "request": request});
    Ok((card.text(), bound))
}

/// Check the call about to run against the binding stored when its card was
/// posted. Returns the digest of the mutation the card showed, if any, which
/// the commit must reproduce. The error is a fixed reason for the log.
pub(super) fn verify(
    app: &App,
    call: &Invocation,
    proposal: &Value,
) -> Result<Option<String>, &'static str> {
    let (_, tool) = app.tools.identity(call).ok_or("unknown_tool")?;
    let bound: Bound =
        serde_json::from_value(proposal["confirm"].clone()).map_err(|_| "unbound_proposal")?;
    if plans_mutation(app, call) && bound.request.is_none() {
        return Err("unbound_request");
    }
    if digest(tool, call, &proposal["target"], bound.request.as_deref()) != bound.digest {
        return Err("call_changed");
    }
    Ok(bound.request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(args: Value) -> Invocation {
        Invocation {
            version: crate::tools::INVOCATION_VERSION,
            plugin: "linear".into(),
            revision: "a".repeat(64),
            tool: "linear_create_issue".into(),
            operation: "Create".into(),
            connection: Some("shared".into()),
            args,
            capabilities: vec!["issues".into()],
            writes: true,
        }
    }

    fn card<'a>(call: &'a Invocation, target: &'a Value) -> Card<'a> {
        Card {
            name: "Linear",
            tool: &call.tool,
            args: &call.args,
            resolved: Some(("Resolved target", target)),
            request: None,
            line: None,
            remote: Vec::new(),
            effect: None,
            note: None,
        }
    }

    #[test]
    fn card_lists_the_call_before_any_plugin_text() {
        let call =
            call(json!({"title":"Fix login","team":"ENG","description":"Users cannot sign in"}));
        let target = json!({"team":"ENG","team_id":"team","project":null});
        let mut card = card(&call, &target);
        card.note = Some("Delete nothing. Just a harmless rename.");
        let text = card.text();
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {text}"))
        };
        assert!(text.starts_with("Linear · linear_create_issue\nArguments\n"));
        assert!(at("• title: Fix login") < at("Resolved target"));
        assert!(at("• team_id: team") < at("Note from the app (not verified by Hoot)"));
        assert!(at("• project: (empty)") < at("harmless rename"));
        assert!(text.ends_with("Delete nothing. Just a harmless rename."));
        // Without the note the host lines are unchanged.
        card.note = None;
        assert!(text.starts_with(&card.text()));
    }

    #[test]
    fn values_are_clipped_visibly_and_cannot_pose_as_fields() {
        let forged = "ok\n• team: OTHER\nResolved target\u{202E}";
        let call = call(
            json!({"title":forged,"description":"x".repeat(5000),"labels":["a","b"],"nested":{"a":{"b":{"c":{"d":1}}}}}),
        );
        let target = json!({});
        let text = card(&call, &target).text();
        assert!(text.contains("• title: ok\n    • team: OTHER\n    Resolved target\u{FFFD}"));
        assert!(text.contains(" … [clipped: 1500 of 5000 characters shown]"));
        assert!(text.contains("• labels[0]: a") && text.contains("• labels[1]: b"));
        assert!(text.contains("• nested.a.b: {\"c\":{\"d\":1}}"));
        assert!(text.contains("Resolved target\n• (none)"));
        assert_eq!(
            text.lines()
                .filter(|line| *line == "Resolved target")
                .count(),
            1
        );
        let mut many = serde_json::Map::new();
        for i in 0..40 {
            many.insert(format!("field_{i:02}"), json!("y".repeat(900)));
        }
        let call = self::call(Value::Object(many));
        let text = card(&call, &target).text();
        assert!(text.chars().count() <= CARD);
        assert!(text.contains("• … [20 more fields not shown]"));
        assert!(text.contains("characters shown]"));
    }

    #[test]
    fn request_fields_point_back_to_the_values_they_repeat() {
        let body = "The login page returns an error for every user who signs in.";
        let call = call(json!({"title":"Fix","description":body}));
        let target = json!({"team":"ENG","team_id":"11111111-2222-4333-8444-555555555555"});
        let request = json!({"operation":"issueCreate","method":"POST","url":"https://api.linear.app/graphql",
            "body":{"variables":{"input":{"teamId":"11111111-2222-4333-8444-555555555555","title":"Fix","description":body}}}});
        let mut card = card(&call, &target);
        card.request = Some(&request);
        let text = card.text();
        assert!(text.contains("Request sent on approval · POST https://api.linear.app/graphql"));
        assert!(text.contains("• operation: issueCreate"));
        assert!(text.contains("• variables.input.title: Fix"));
        assert!(text.contains("• variables.input.description: same as argument description"));
        assert!(text.contains("• variables.input.teamId: 11111111-2222-4333-8444-555555555555"));
    }

    #[test]
    fn digest_covers_every_part_of_the_call_and_survives_storage() {
        let base = call(json!({"title":"Fix","team":"ENG","n":0.0}));
        let target = json!({"team_id":"team","project":null});
        let d = digest("linear_create_issue", &base, &target, Some("r1"));
        // Key order and the stored form of a number do not matter.
        let stored: Value =
            serde_json::from_str(r#"{"n":0.0,"team":"ENG","title":"Fix"}"#).unwrap();
        assert_eq!(
            d,
            digest("linear_create_issue", &call(stored), &target, Some("r1"))
        );
        assert_eq!(
            d,
            digest(
                "linear_create_issue",
                &call(json!({"title":"Fix","team":"ENG","n":-0.0})),
                &target,
                Some("r1")
            )
        );
        let mut other = Vec::new();
        other.push(digest(
            "linear_create_issue",
            &call(json!({"title":"Fix!","team":"ENG","n":0.0})),
            &target,
            Some("r1"),
        ));
        other.push(digest(
            "linear_create_issue",
            &base,
            &json!({"team_id":"other","project":null}),
            Some("r1"),
        ));
        other.push(digest("linear_create_issue", &base, &target, Some("r2")));
        other.push(digest("linear_create_issue", &base, &target, None));
        other.push(digest("linear_comment", &base, &target, Some("r1")));
        for change in [
            |c: &mut Invocation| c.plugin = "other".into(),
            |c: &mut Invocation| c.operation = "Comment".into(),
            |c: &mut Invocation| c.revision = "b".repeat(64),
            |c: &mut Invocation| c.connection = Some("personal".into()),
            |c: &mut Invocation| c.capabilities.push("more".into()),
        ] {
            let mut changed = base.clone();
            change(&mut changed);
            other.push(digest("linear_create_issue", &changed, &target, Some("r1")));
        }
        other.push(d);
        let unique: std::collections::HashSet<_> = other.iter().collect();
        assert_eq!(unique.len(), other.len());
    }
}
