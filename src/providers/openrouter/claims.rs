//! A final answer must not deny tool use the host ledger recorded.
//! Matching is narrow: only general claims that no tool ran. The host cannot
//! tell which tool reached the web, so a sentence about web access stands.

pub(crate) const REPLACED: &str = "I used tools for this request.";
pub(crate) const EMPTY: &str = "I used tools but couldn't summarize the results.";

type Pattern = &'static [&'static [&'static str]];

const BE: &[&str] = &["is", "are", "was", "were", ""];
const VERBS: &[&str] = &["have", "use", "call", "run", "access"];
const WEB: &[&str] = &[
    "web",
    "internet",
    "online",
    "browse",
    "browsing",
    "search",
    "searches",
    "searching",
];

// "" marks an optional slot.
const TOOLS: &[Pattern] = &[
    &[
        &["no"],
        &["tool", "tools"],
        BE,
        &["currently", ""],
        &["available", "offered", "enabled", "accessible"],
    ],
    &[
        &["not"],
        VERBS,
        &["access", ""],
        &["to", ""],
        &["any", ""],
        &["tools"],
    ],
    &[
        &["not"],
        VERBS,
        &["access", ""],
        &["to", ""],
        &["any"],
        &["tool"],
    ],
    &[
        &["no"],
        &["tool"],
        &["calls"],
        &["were", "was", ""],
        &["made", "run", "ran", "executed", "performed", "used"],
    ],
    &[
        &["no"],
        &["tools"],
        &["were"],
        &["used", "called", "run", "invoked", "executed"],
    ],
    &[&["without"], &["using", ""], &["any", ""], &["tools"]],
    &[&["without"], &["any", ""], &["tool"], &["access", "calls"]],
];

fn words(sentence: &str) -> Vec<String> {
    let lower = sentence
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    let mut out = Vec::new();
    for word in lower.split(|c: char| !(c.is_alphanumeric() || c == '\'')) {
        let word = word.trim_matches('\'');
        match word {
            "" => {}
            "cannot" | "can't" => out.extend(["can", "not"].map(String::from)),
            "won't" => out.extend(["will", "not"].map(String::from)),
            _ => match word.strip_suffix("n't") {
                Some(stem) => out.extend([stem.to_owned(), "not".into()]),
                None => out.push(word.to_owned()),
            },
        }
    }
    out
}

fn at(words: &[String], slots: &[&[&str]]) -> bool {
    let Some((slot, rest)) = slots.split_first() else {
        return true;
    };
    let word = words.first().map(String::as_str);
    (word.is_some_and(|w| slot.contains(&w)) && at(&words[1..], rest))
        || (slot.contains(&"") && at(words, rest))
}

fn claims(sentence: &str) -> bool {
    let words = words(sentence);
    if words.iter().any(|word| WEB.contains(&word.as_str())) {
        return false;
    }
    // Only correct a denial by the speaker or an explicit denial of
    // execution. Instructions about how a person can work unaided stand.
    let speaker = words.first().is_some_and(|s| s == "i" || s == "we");
    let general = words.first().is_some_and(|s| s == "no");
    (speaker || general) && (0..words.len()).any(|i| TOOLS.iter().any(|p| at(&words[i..], p)))
}

// A sentence ends at terminal punctuation and keeps its trailing space.
fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if !matches!(c, '.' | '!' | '?') {
            continue;
        }
        let mut end = None;
        while let Some(&(j, next)) = chars.peek().filter(|(_, n)| n.is_whitespace()) {
            end = Some(j + next.len_utf8());
            chars.next();
        }
        if let Some(end) = end {
            out.push(&line[start..end]);
            start = end;
        }
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
    out
}

/// Replace a denial of recorded tool use with a host-owned sentence.
/// Quotes and code blocks are left as written. None when nothing matched.
pub(crate) fn correct(text: &str, ran: bool) -> Option<String> {
    if !ran {
        return None;
    }
    let mut fenced = false;
    let mut replaced = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            fenced = !fenced;
        }
        if fenced || trimmed.starts_with("```") || trimmed.starts_with('>') {
            lines.push(line.to_owned());
            continue;
        }
        let mut kept = String::new();
        let mut dropped = false;
        for sentence in sentences(line) {
            if claims(sentence) {
                dropped = true;
                if !replaced {
                    replaced = true;
                    let lead = &sentence[..sentence.len() - sentence.trim_start().len()];
                    let tail = &sentence[sentence.trim_end().len()..];
                    kept.push_str(&format!("{lead}{REPLACED}{tail}"));
                }
            } else {
                kept.push_str(sentence);
            }
        }
        if !dropped || !kept.trim().is_empty() {
            lines.push(kept.trim_end().to_owned());
        }
    }
    if !replaced {
        return None;
    }
    let out = lines.join("\n");
    let rest = out.replace(REPLACED, "");
    Some(if rest.trim().is_empty() {
        EMPTY.to_owned()
    } else {
        out.trim().to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denials_after_recorded_calls_are_replaced() {
        for claim in [
            "No tools are available this turn.",
            "I don’t have access to any tools.",
            "I did not use any tools.",
            "No tool calls were made.",
            "I answered without using tools.",
        ] {
            let text = format!("Exa lists two releases. {claim} Version 2 is newest.");
            assert_eq!(
                correct(&text, true).as_deref(),
                Some("Exa lists two releases. I used tools for this request. Version 2 is newest."),
                "{claim}"
            );
        }
    }

    #[test]
    fn only_the_first_denial_becomes_the_host_sentence() {
        let text = "No tool calls were made.\nResult: v2.\nI do not have any tools.";
        assert_eq!(
            correct(text, true).as_deref(),
            Some("I used tools for this request.\nResult: v2.")
        );
        assert_eq!(
            correct("No tools are available, so I can't answer.", true).as_deref(),
            Some(EMPTY)
        );
    }

    #[test]
    fn legitimate_text_is_unchanged() {
        for text in [
            "You can reproduce this without tools.",
            "This works without any tool access.",
            "The search returned no results.",
            "No search results matched that filter.",
            "I couldn't run the search because the provider was unavailable.",
            "I was unable to perform a web search: the read failed.",
            "No search was run.",
            "I didn't run a web search.",
            "I don't have a search tool.",
            "I can't browse the web.",
            "No tools are available for web search.",
            "I don't have access to any tools that reach the internet.",
            "I don't have a Jira tool in this channel.",
            "The Jira tools were not available.",
            "No tool calls remain in the budget.",
            "Ask an admin to enable the tool.",
            "Search found 3 hits. Not available: pricing.",
            "> No tools are available this turn.",
            "```\nno tools were used\n```",
        ] {
            assert_eq!(correct(text, true), None, "{text}");
        }
    }

    #[test]
    fn claims_need_recorded_host_activity() {
        let text = "No tools are available. Version 2 is newest.";
        assert_eq!(correct(text, false), None);
        assert_eq!(
            correct(text, true).as_deref(),
            Some("I used tools for this request. Version 2 is newest.")
        );
    }
}
