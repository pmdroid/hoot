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
                ) {
                    shrink(v, size);
                }
            }
        }
        Value::String(s) => *s = excerpt(s, size),
        _ => (),
    }
}

pub(super) fn evidence(text: &str, room: usize) -> String {
    if json!(text).to_string().len() <= room {
        return text.into();
    }
    if let Ok(mut data @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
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
        let clipped = excerpt(text, size);
        if json!(clipped).to_string().len() <= room {
            return clipped;
        }
        size = size * 3 / 4;
    }
    "[truncated]".into()
}

// Never detach a tool message from its call, rewrite an argument or
// shorten the active question. Older messages yield space first.
pub(super) fn request(body: &mut Value, cap: usize) {
    let mut excess = body.to_string().len().saturating_sub(cap);
    if excess == 0 {
        return;
    }
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    let Some(current) = messages.iter().rposition(|m| m["role"] == "user") else {
        return;
    };
    for (i, m) in messages.iter_mut().enumerate() {
        if i == 0 || (i >= current && m["role"] != "tool") {
            continue;
        }
        let content = &mut m["content"];
        let Some(s) = content.as_str() else { continue };
        let old = content.to_string().len();
        if old < 512 {
            continue;
        }
        let clipped = evidence(s, old.saturating_sub(excess).max(384));
        *content = json!(clipped);
        excess = excess.saturating_sub(old.saturating_sub(content.to_string().len()));
        if excess == 0 {
            break;
        }
    }
}

pub(crate) fn history(turns: &mut Vec<crate::Turn>) {
    let mut room = 12000;
    let count = turns.len();
    for (i, t) in turns.iter_mut().enumerate().rev() {
        let share = room / (i + 1);
        let target = if i + 1 == count {
            share.min(3000)
        } else {
            share
        };
        t.question = excerpt(&t.question, target / 2);
        t.answer = excerpt(&t.answer, target / 2);
        room = room.saturating_sub(t.question.len() + t.answer.len());
    }
    // Count JSON escapes and framing before merging with live Slack. The
    // complete request still passes the model context and run token checks.
    let mut remaining = 16_384usize - 2;
    let mut keep = 0;
    for turn in turns.iter().rev() {
        let size = serde_json::to_vec(turn).expect("serializable turn").len() + 1;
        let Some(left) = remaining.checked_sub(size) else {
            break;
        };
        remaining = left;
        keep += 1;
    }
    turns.drain(..count - keep);
}

#[test]
fn clipping_preserves_middle_metadata() {
    let padding = "⏱".repeat(9000);
    let data = json!({"start":padding,"evidence_id":"e34","from":"2026-01-01T10:00Z","access":"denied","contradictions":["no spike"],"title":padding});
    let short = evidence(&data.to_string(), 900);
    for marker in ["e34", "10:00Z", "denied", "no spike", "[truncated]"] {
        assert!(short.contains(marker))
    }
    assert!(json!(short).to_string().len() <= 900);
}

#[test]
fn escaped_turns_fit_the_serialized_window() {
    let mut turns: Vec<_> = (0..50)
        .map(|i| crate::Turn {
            ts: i.to_string(),
            reply_ts: format!("{i}.1"),
            actor: "U1".into(),
            question: "\u{1}".repeat(300),
            answer: "\u{2}".repeat(500),
        })
        .collect();
    history(&mut turns);
    assert_eq!(turns.last().unwrap().ts, "49");
    assert!(serde_json::to_vec(&turns).unwrap().len() <= 16384);
}
