use super::{timestamp, valid_id};

#[derive(PartialEq, Eq)]
pub(super) struct Link {
    pub host: String,
    pub channel: String,
    pub ts: String,
    pub parent: Option<String>,
}

impl Link {
    // Parse a Slack identifier, never a request URL. Reject normalization,
    // escapes, alternate authorities, duplicate keys and misleading labels.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = if let Some(inner) = raw.strip_prefix('<') {
            inner.strip_suffix('>')?
        } else {
            raw
        };
        let (host, path) = raw.strip_prefix("https://")?.split_once("/archives/")?;
        let name = host.strip_suffix(".slack.com")?;
        if !(1..=63).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        let (channel, tail) = path.split_once("/p")?;
        let (digits, query) = tail
            .split_once('?')
            .map_or((tail, None), |(d, q)| (d, Some(q)));
        if !valid_id(channel, "C")
            || digits.len() != 16
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || digits.starts_with('0')
        {
            return None;
        }
        let ts = format!("{}.{}", &digits[..10], &digits[10..]);
        let mut parent = None;
        let mut cid = false;
        if let Some(query) = query {
            for pair in query.replace("&amp;", "&").split('&') {
                match pair.split_once('=')? {
                    ("cid", id) if !cid && id == channel => cid = true,
                    ("thread_ts", root)
                        if parent.is_none()
                            && timestamp(root)
                            && root.len() == 17
                            && !root.starts_with('0')
                            && root <= ts.as_str() =>
                    {
                        parent = Some(root.to_owned())
                    }
                    _ => return None,
                }
            }
        }
        Some(Self {
            host: host.into(),
            channel: channel.into(),
            ts,
            parent,
        })
    }
}

// Only a direct instruction in the admitted human turn can opt in. Never
// search a transcript for URLs or accept a destination from a tool call.
pub(super) fn request(text: &str) -> Option<&str> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let command = lower.strip_prefix("please ").unwrap_or(&lower);
    for verb in [
        "answer",
        "reply",
        "respond",
        "post the answer",
        "continue the investigation",
        "continue investigating",
    ] {
        let Some(rest) = command.strip_prefix(verb) else {
            continue;
        };
        let rest = rest.strip_prefix(" the question").unwrap_or(rest);
        for phrase in [
            " to this question in",
            " to this question",
            " this question in",
            " in this other thread",
            " in the other thread",
            " in this thread",
            " in that thread",
            " in the linked thread",
            " in",
            " to this message",
        ] {
            if let Some(tail) = rest.strip_prefix(phrase)
                && (tail.is_empty() || tail.starts_with([':', ' ', '\n']))
            {
                let raw = text[text.len() - tail.len()..]
                    .trim_start_matches(':')
                    .trim();
                if matches!(
                    phrase,
                    " in" | " to this question" | " to this question in" | " this question in"
                ) && !raw.trim_start_matches('<').starts_with("https://")
                {
                    return None;
                }
                for suffix in [
                    " with what we found",
                    " and continue the investigation there",
                    " and continue investigating there",
                ] {
                    if raw.to_ascii_lowercase().ends_with(suffix) {
                        return Some(raw[..raw.len() - suffix.len()].trim_end());
                    }
                }
                return Some(raw);
            }
        }
    }
    None
}
