//! Shared durable-content validation. Markdown and references are inert data;
//! free-form text is accepted, while credentials, credential URLs, private
//! markers, invalid text and size violations get fixed rejection reasons.
const SECRETS: &str = "xoxb- xoxp- xoxa- xoxr- xapp- ghp_ gho_ ghs_ ghu_ _pat_ sk-proj- sk-or- sk-ant- akia authorization: api_key= api-key: apikey= access_key=
password= passwd= token= secret= token: password: secret: client_secret=";
pub(crate) fn validate_note(text: &str, max_bytes: usize) -> Result<(), &'static str> {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("invalid_encoding");
    }
    if text.len() > max_bytes {
        return Err("too_long");
    }
    if text.chars().filter(|c| c.is_alphanumeric()).count() < 4 {
        return Err("too_short");
    }
    if credential_url(text) {
        return Err("invalid_link");
    }
    let lower = text.to_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let email = text.split_whitespace().any(|word| {
        !word.contains("://")
            && word
                .trim_matches(|c: char| ".,;:()[]<>\"'`".contains(c))
                .split_once('@')
                .is_some_and(|(u, h)| !u.is_empty() && h.contains('.') && !h.contains('/'))
    });
    if email
        || [
            "only for me",
            "just for me",
            "<@",
            "user:",
            "assistant:",
            "secret token",
        ]
        .iter()
        .any(|word| lower.contains(word))
        || lower.contains("bearer ")
        || lower.contains("bearer\t")
        || (lower.contains("-----begin") && lower.contains("private key-----"))
        || SECRETS.split_whitespace().any(|p| compact.contains(p))
    {
        return Err("private_content");
    }
    Ok(())
}
pub(crate) fn unquoted_lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut closing = None;
    for c in text.chars() {
        if let Some(end) = closing {
            if c == end {
                closing = None;
            }
            continue;
        }
        match c {
            '“' => closing = Some('”'),
            '‘' => closing = Some('’'),
            '"' => closing = Some('"'),
            _ => {
                for lower in c.to_lowercase() {
                    out.push(if lower == '’' { '\'' } else { lower });
                }
            }
        }
    }
    out
}
pub(super) fn negative_intent(text: &str) -> bool {
    let lower = unquoted_lower(text);
    "don't remember|do not remember|don't save|do not save|don't store|do not store|forget |don't memorize|do not memorize"
        .split('|')
        .any(|term| lower.contains(term))
}
pub(crate) fn title_for(text: &str, max_bytes: usize) -> String {
    let mapped: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " .,-_()/".contains(c) {
                c
            } else {
                ' '
            }
        })
        .collect();
    let joined = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = max_bytes.min(joined.len());
    let title = joined[..joined.floor_char_boundary(end)].trim();
    if title.is_empty() {
        "Saved note".into()
    } else {
        title.into()
    }
}
fn credential_url(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let after = &rest[pos + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || "\"'`<>()[]{}".contains(c))
            .unwrap_or(after.len());
        let authority = after[..end].split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return true;
        }
        rest = &after[end..];
        if end == after.len() {
            break;
        }
    }
    false
}
#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) const ACCEPTED: &[&str] = &[
        "Gmail.SendEmail(recipient, subject, body)",
        "The failing check is at apps/cli/src/cli.test.ts:39.",
        "```sql\nSELECT 名前, 説明 FROM 商品 WHERE 価格 < 1000; -- 多言語\n```",
        "Reference: https://example.com/docs/guide",
    ];
    pub(crate) const REJECTED: &[(&str, &str)] = &[
        ("Authorization: Bearer synthetic-token", "private_content"),
        ("api_key=abcd1234", "private_content"),
        ("https://user:pass@example.com/private", "invalid_link"),
        (
            "```bash\ncurl https://user:pass@example.com\n```",
            "invalid_link",
        ),
        ("```text\nBearer synthetic-value\n```", "private_content"),
        ("User: question\nAssistant: answer", "private_content"),
        ("\0", "invalid_encoding"),
    ];
}
