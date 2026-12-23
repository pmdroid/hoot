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

/// Both bounds a wire request must fit. `tokens` is compared with a
/// conservative preflight estimate, never a provider-measured count.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Limit {
    pub bytes: usize,
    pub tokens: usize,
}

/// One token per serialized byte. Byte-level tokenizers never emit more
/// tokens than bytes, so this overestimates; reported usage is checked later.
pub(super) fn estimate(body: &Value) -> usize {
    body.to_string().len()
}

// Never detach a tool message from its call, rewrite an argument or
// shorten the active question. Older messages yield space first and the
// newest tool result stays intact unless nothing older is left to clip.
// Token and byte pressure trigger independently; both are measured on the
// final serialized body, including schemas and counters.
pub(super) fn request(body: &mut Value, limit: Limit) {
    let before = body.to_string().len();
    let over_bytes = before.saturating_sub(limit.bytes);
    let over_tokens = estimate(body).saturating_sub(limit.tokens);
    let mut excess = over_bytes.max(over_tokens);
    if excess == 0 {
        return;
    }
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    let Some(current) = messages.iter().rposition(|m| m["role"] == "user") else {
        return;
    };
    let newest = messages.iter().rposition(|m| m["role"] == "tool");
    let mut clipped = 0;
    for keep_newest in [true, false] {
        for (i, m) in messages.iter_mut().enumerate() {
            if i == 0 || (i >= current && m["role"] != "tool") {
                continue;
            }
            if keep_newest == (Some(i) == newest) {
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
        if excess == 0 {
            break;
        }
    }
    // Sizes and counts only, never content.
    tracing::info!(
        event = "model.compact",
        pressure = match (over_bytes > 0, over_tokens > 0) {
            (true, true) => "both",
            (true, false) => "bytes",
            _ => "tokens",
        },
        before,
        after = body.to_string().len(),
        clipped,
        "compacted request"
    );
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
fn token_and_byte_pressure_compact_oldest_results_and_keep_the_protocol() {
    let original = rounds(11, 1500);
    let size = original.to_string().len();
    let open = Limit {
        bytes: size,
        tokens: size,
    };
    let mut same = original.clone();
    request(&mut same, open);
    assert_eq!(same, original);

    let tight = size / 3;
    for limit in [
        Limit {
            bytes: size * 2,
            tokens: tight,
        },
        Limit {
            bytes: tight,
            tokens: usize::MAX,
        },
    ] {
        let mut body = original.clone();
        request(&mut body, limit);
        assert!(body.to_string().len() <= tight && estimate(&body) <= tight);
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
