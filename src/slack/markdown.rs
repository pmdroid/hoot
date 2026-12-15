//! Render a small CommonMark subset into Slack's verbatim mrkdwn. Never copy
//! Markdown link targets, HTML or Slack control sequences into active markup.
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::fmt::Write;

fn escaped(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render(body: &str, links: Option<(&[crate::Grant], &str)>) -> String {
    let mut out = String::new();
    let mut lists = Vec::new();
    let mut bold = 0;
    let mut autolink = false;
    for event in Parser::new_ext(body, Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Start(Tag::Link {
                link_type: pulldown_cmark::LinkType::Autolink,
                ..
            }) => autolink = true,
            Event::End(TagEnd::Link) => autolink = false,
            Event::Text(url) if autolink => {
                if let Some(link) = links.and_then(|(scope, dashboard)| {
                    if url.as_ref() == dashboard {
                        Some(format!("<{dashboard}|Hoot Apps>"))
                    } else {
                        super::citation(&url, scope)
                    }
                }) {
                    out.push_str(&link);
                } else {
                    out.push_str(&escaped(&url));
                }
            }
            Event::Start(Tag::Heading { .. } | Tag::Strong) => {
                if bold == 0 {
                    out.push('*')
                }
                bold += 1;
            }
            Event::End(end @ (TagEnd::Heading(_) | TagEnd::Strong)) => {
                bold -= 1;
                if bold == 0 {
                    out.push('*')
                }
                if matches!(end, TagEnd::Heading(_)) {
                    out.push('\n')
                }
            }
            Event::Start(Tag::Emphasis) | Event::End(TagEnd::Emphasis) => out.push('_'),
            Event::Start(Tag::Strikethrough) | Event::End(TagEnd::Strikethrough) => out.push('~'),
            Event::Start(Tag::List(first)) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n')
                }
                lists.push(first);
            }
            Event::Start(Tag::Item) => {
                out.push_str(&"  ".repeat(lists.len().saturating_sub(1).min(6)));
                if let Some(Some(n)) = lists.last_mut() {
                    let _ = write!(out, "{n}. ");
                    *n += 1;
                } else {
                    out.push_str("• ")
                }
            }
            Event::End(TagEnd::Item) => {
                if !out.ends_with('\n') {
                    out.push('\n')
                }
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
                if lists.is_empty() {
                    out.push('\n')
                }
            }
            Event::Start(Tag::CodeBlock(_)) => out.push_str("```\n"),
            Event::End(TagEnd::CodeBlock) => out.push_str("```\n\n"),
            Event::Code(text) => {
                let _ = write!(out, "`{}`", escaped(&text));
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                out.push_str(&escaped(&text))
            }
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::End(TagEnd::Paragraph) => {
                out.push_str(if lists.is_empty() { "\n\n" } else { "\n" })
            }
            Event::Rule => out.push_str("────\n"),
            _ => {}
        }
    }
    if out.trim().is_empty() {
        escaped(body)
    } else {
        out.trim().to_owned()
    }
}

// Split on paragraph or word boundaries, preserving UTF-8 and Slack entities.
// Reopen fenced blocks so Slack displays long code samples as code throughout.
pub(super) fn sections(body: &str, links: Option<(&[crate::Grant], &str)>) -> Vec<String> {
    let text = render(body, links);
    let mut rest = text.as_str();
    let mut parts = vec![];
    let mut fenced = false;
    while !rest.is_empty() {
        let limit = if fenced || rest.contains("```") {
            2992
        } else {
            3000
        };
        let end = if let Some((index, _)) = rest.char_indices().nth(limit) {
            let head = &rest[..index];
            let mut cut = head
                .rfind('\n')
                .or_else(|| head.rfind(char::is_whitespace))
                .filter(|i| *i > index / 2)
                .unwrap_or(index);
            // Raw angle brackets only survive rendering for approved links.
            if let Some(i) = rest[..cut].rfind('<')
                && i > 0
                && !rest[i..cut].contains('>')
            {
                cut = i;
            }
            if let Some(i) = rest[..cut].rfind('&')
                && i > 0
                && cut - i < 5
                && !rest[i..cut].contains(';')
            {
                cut = i
            }
            if cut > 0 && rest[cut..].starts_with('`') {
                let ticks = cut - rest[..cut].trim_end_matches('`').len();
                cut -= ticks % 3;
            }
            cut
        } else {
            rest.len()
        };
        let (part, next) = rest.split_at(end);
        let mut block = if fenced {
            String::from("```\n")
        } else {
            String::new()
        };
        block.push_str(part);
        fenced ^= part.matches("```").count() % 2 == 1;
        if fenced {
            block.push_str("\n```")
        }
        if !block.trim().is_empty() {
            parts.push(block)
        }
        rest = next.strip_prefix('\n').unwrap_or(next);
    }
    parts
}

pub(super) fn citation(line: &str) -> Option<String> {
    use crate::providers::github::{owner, repo};
    let path = line.strip_prefix("https://")?;
    let parts: Vec<_> = path.split('/').collect();
    let label = match parts.as_slice() {
        ["slack.com", "archives", channel, post]
            if super::valid_id(channel, "C")
                && post.strip_prefix('p').is_some_and(|ts| {
                    (7..=18).contains(&ts.len()) && ts.bytes().all(|b| b.is_ascii_digit())
                }) =>
        {
            "Slack message".into()
        }
        ["github.com", org, name] if owner(org) && repo(name) => format!("{org}/{name}"),
        ["github.com", org, name, kind @ ("pull" | "issues"), id]
            if owner(org)
                && repo(name)
                && id.parse::<u64>().is_ok_and(|n| n.to_string() == *id) =>
        {
            let kind = if *kind == "pull" { "PR" } else { "Issue" };
            format!("{org}/{name} {kind} #{id}")
        }
        ["linear.app", team, "issue", id] if owner(team) && crate::tools::issue_key(id).is_ok() => {
            format!("Linear {id}")
        }
        [host, ..]
            if crate::providers::datadog::valid(host.strip_prefix("app.").unwrap_or(host)) =>
        {
            match &parts[1..] {
                ["logs"] => "Datadog logs",
                ["apm", "traces"] => "Datadog traces",
                ["monitors", "manage"] => "Datadog monitors",
                ["metric", "explorer"] => "Datadog metrics",
                _ => return None,
            }
            .into()
        }
        _ => return None,
    };
    Some(format!("<{line}|{label}>"))
}
