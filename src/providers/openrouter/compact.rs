use super::*;

// Keep both ends and salient passages from the middle, including negative
// findings. Count JSON escaping again at the actual transport boundary.
fn excerpt(text: &str, size: usize) -> String {
    if text.len() <= size {
        return text.into();
    }
    let head = text.floor_char_boundary(size / 3);
    let tail = text.ceil_char_boundary(text.len() - size / 4);
    let mut out = format!("{} [truncated] ", &text[..head]);
    let middle = &text[head..tail];
    let lower = middle.to_ascii_lowercase();
    let mut spans = Vec::new();
    for marker in [
        "evidence_id",
        "denied",
        "access",
        "contradict",
        "conflict",
        "however",
        "but ",
        "utc",
        "20",
        "ref:",
        "unavailable",
        "missing",
        "not ",
        "no ",
        "error",
        "fail",
        "partial",
        "incomplete",
    ] {
        if let Some(i) = lower.find(marker) {
            spans.push((
                middle.floor_char_boundary(i.saturating_sub(40)),
                middle.ceil_char_boundary((i + 64).min(middle.len())),
            ));
        }
    }
    spans.sort_unstable();
    let mut last = 0;
    for (a, b) in spans {
        if b > last && out.len() + b - a + 4 <= size * 3 / 4 {
            out.push_str(&middle[a.max(last)..b]);
            out.push_str(" … ");
            last = b;
        }
    }
    out.push_str(&text[tail..]);
    out
}

fn shrink(value: &mut Value, size: usize) {
    match value {
        Value::Array(values) => {
            for v in values {
                shrink(v, size)
            }
        }
        Value::Object(fields) => {
            for (k, v) in fields {
                if !matches!(
                    k.as_str(),
                    "id" | "evidence_id"
                        | "from"
                        | "to"
                        | "timestamp"
                        | "access"
                        | "scope"
                        | "contradictions"
                        | "status"
                        | "note"
                        | "partial"
                        | "coverage"
                        | "truncated"
                ) {
                    shrink(v, size);
                }
            }
        }
        Value::String(s) => *s = excerpt(s, size),
        _ => (),
    }
}

pub(crate) fn evidence(text: &str, room: usize) -> String {
    if json!(text).to_string().len() <= room {
        return text.into();
    }
    if let Ok(mut data @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
        if data.is_object() {
            data["truncated"] = json!(true);
        }
        let mut size = room / 2;
        while size >= 64 {
            shrink(&mut data, size);
            let clipped = data.to_string();
            if json!(clipped).to_string().len() <= room {
                return clipped;
            }
            size /= 2;
        }
    }
    let mut size = room;
    while size >= 32 {
        let clipped = json!({"truncated":true,"excerpt":excerpt(text,size)}).to_string();
        if json!(clipped).to_string().len() <= room {
            return clipped;
        }
        size = size * 3 / 4;
    }
    r#"{"truncated":true}"#.into()
}

fn clip(body: &mut Value, limit: usize, newest_too: bool) -> usize {
    let mut excess = body.to_string().len().saturating_sub(limit);
    if excess == 0 {
        return 0;
    }
    let Some(messages) = body["messages"].as_array_mut() else {
        return 0;
    };
    let Some(current) = messages.iter().rposition(|m| m["role"] == "user") else {
        return 0;
    };
    let newest = messages.iter().rposition(|m| m["role"] == "tool");
    let mut clipped = 0;
    for (i, m) in messages.iter_mut().enumerate() {
        if i == 0 || (i >= current && m["role"] != "tool") {
            continue;
        }
        if newest_too != (Some(i) == newest) {
            continue;
        }
        let user = m["role"] == "user";
        let content = &mut m["content"];
        let Some(s) = content.as_str() else { continue };
        // Recall has its own structured trimming and revision accounting.
        // Never turn that envelope into a fragment that cannot be pinned.
        let old = content.to_string().len();
        if old < 512 || (user && crate::recall::is_envelope(s)) {
            continue;
        }
        let reduced = evidence(s, old.saturating_sub(excess).max(384));
        *content = json!(reduced);
        clipped += 1;
        excess = excess.saturating_sub(old.saturating_sub(content.to_string().len()));
        if excess == 0 {
            break;
        }
    }
    clipped
}

// Never detach a tool message from its call, rewrite an argument or
// shorten the active question. Older messages yield space first and the
// newest tool result stays intact unless nothing older is left to clip.
// The size is measured on the
// final serialized body, including schemas and counters.
pub(super) fn request(body: &mut Value, limit: usize) {
    let before = body.to_string().len();
    if before <= limit {
        return;
    }
    let older = clip(body, limit, false);
    let dropped = drop_oldest_rounds(body, limit);
    let clipped = older + clip(body, limit, true);
    // Sizes and counts only, never content.
    tracing::info!(
        event = "model.compact",
        before,
        after = body.to_string().len(),
        clipped,
        dropped,
        "compacted request"
    );
}

const NOTE_ROOM: usize = 512;

fn drop_oldest_rounds(body: &mut Value, limit: usize) -> usize {
    if body.to_string().len() <= limit {
        return 0;
    }
    let mut names = std::collections::BTreeMap::<String, usize>::new();
    let mut dropped = 0;
    while body.to_string().len().saturating_add(NOTE_ROOM) > limit {
        let Some(messages) = body["messages"].as_array_mut() else {
            break;
        };
        let asked = |m: &Value| m["tool_calls"].as_array().is_some_and(|c| !c.is_empty());
        let Some(first) = messages.iter().position(asked) else {
            break;
        };
        if messages.iter().rposition(asked) == Some(first) {
            break;
        }
        let answers = messages[first + 1..]
            .iter()
            .take_while(|m| m["role"] == "tool")
            .count();
        for message in messages.drain(first..=first + answers) {
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                if let Some(name) = call["function"]["name"].as_str() {
                    *names.entry(name.to_owned()).or_default() += 1;
                }
            }
        }
        dropped += 1;
    }
    if dropped > 0 {
        let list: Vec<String> = names.iter().map(|(n, c)| format!("{n} x{c}")).collect();
        let note = format!(
            "The oldest tool calls and their results were removed to fit this request: {}. Continue from what remains and do not repeat actions that change something.",
            list.join(", ")
        );
        let _ = super::budget::append_system(&mut body["messages"][0]["content"], &note);
    }
    dropped
}

#[test]
fn clipping_preserves_middle_metadata() {
    let padding = "⏱".repeat(9000);
    let log = format!("{padding} However p99 did not change and no spike appeared. {padding}");
    let data = json!({"start":padding,"evidence_id":"e34","from":"2026-01-01T10:00Z","access":"denied","contradictions":["no spike"],"title":padding,
        "log":log,"partial":true,"coverage":"2 of 5 pages","status":"approval_required"});
    let short = evidence(&data.to_string(), 1400);
    let parsed = serde_json::from_str::<Value>(&short).unwrap();
    assert_eq!(parsed["truncated"], true);
    for marker in [
        "e34",
        "10:00Z",
        "denied",
        "no spike",
        "[truncated]",
        "did not change",
        "2 of 5 pages",
        "approval_required",
    ] {
        assert!(short.contains(marker), "{marker}")
    }
    assert_eq!(parsed["partial"], true);
    assert!(short.contains('⏱') && !short.contains('\u{fffd}'));
    assert!(json!(short).to_string().len() <= 1400);
}

/// `rounds` completed CI reads, each with a ~`3 * size` byte log.
#[cfg(test)]
pub(super) fn rounds(rounds: usize, size: usize) -> Value {
    let mut messages = vec![
        json!({"role":"system","content":"sys"}),
        json!({"role":"user","content":"Why did CI fail?"}),
    ];
    for i in 0..rounds {
        let id = format!("call-{i}");
        let args = json!({"job":i}).to_string();
        messages.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"ci_read_job","arguments":args}}]}));
        let pad = "⏱".repeat(size / 2);
        let log = format!("{pad} error: src/budget.rs:311 mismatched types {pad}");
        let result = json!({"job_id":format!("job-{i}"),"step":"cargo test","status":"failed","location":"src/budget.rs:311",
            "partial":true,"coverage":"2 of 3 shards","url":"https://ci.invalid/run/7","log":log});
        messages.push(json!({"role":"tool","tool_call_id":id,"content":result.to_string()}));
    }
    json!({"model":"m","messages":messages,"tools":[{"type":"function","function":{"name":"ci_read_job","parameters":{}}}]})
}

#[test]
fn size_pressure_compacts_oldest_results_and_keeps_the_protocol() {
    let original = rounds(11, 1500);
    let size = original.to_string().len();
    let mut same = original.clone();
    request(&mut same, size);
    assert_eq!(same, original);

    let tight = size / 3;
    {
        let mut body = original.clone();
        request(&mut body, tight);
        assert!(body.to_string().len() <= tight);
        let (before, after) = (
            original["messages"].as_array().unwrap(),
            body["messages"].as_array().unwrap(),
        );
        assert_eq!(before.len(), after.len());
        for (old, new) in before.iter().zip(after) {
            // Roles, IDs, order and call arguments never change.
            assert_eq!(old["role"], new["role"]);
            assert_eq!(old["tool_call_id"], new["tool_call_id"]);
            assert_eq!(old["tool_calls"], new["tool_calls"]);
            if old["role"] == "tool" {
                let result: Value = serde_json::from_str(new["content"].as_str().unwrap()).unwrap();
                for key in ["job_id", "location", "coverage", "status", "url", "partial"] {
                    let expected: Value =
                        serde_json::from_str(old["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result[key], expected[key], "{key}");
                }
            }
        }
        assert!(
            after[3]["content"]
                .as_str()
                .unwrap()
                .contains("[truncated]")
        );
        // The newest result is intact because older ones yielded enough.
        assert_eq!(before.last(), after.last());
    }
}

#[test]
fn the_oldest_tool_rounds_are_dropped_when_shortening_is_not_enough() {
    let mut body = rounds(40, 1500);
    let newest = body["messages"].as_array().unwrap().last().unwrap().clone();
    let limit = 12_000;
    request(&mut body, limit);
    assert!(body.to_string().len() <= limit);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[1]["content"], "Why did CI fail?");
    assert_eq!(*messages.last().unwrap(), newest);
    assert!(messages[0]["content"].to_string().contains("ci_read_job"));
    for (i, m) in messages.iter().enumerate() {
        if m["role"] == "tool" {
            assert_eq!(messages[i - 1]["tool_calls"][0]["id"], m["tool_call_id"]);
        }
    }
}
