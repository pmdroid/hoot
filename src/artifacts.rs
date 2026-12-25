//! Static fragments only. No URL, script or file path from a tool. Hoot no
//! longer renders pages: what is left validates and exports the static HTML
//! of mockups made before, checks PNGs and keeps markup out of Slack.
use anyhow::Result;

mod css;
mod fragment;
pub(crate) use fragment::normalize;

#[cfg(test)]
pub fn problem(html: &str) -> Option<&'static str> {
    fragment::parse(html).err()
}

#[cfg(test)]
pub fn valid(html: &str) -> bool {
    problem(html).is_none()
}

/// The canonical stylesheet, or the fixed cause it was refused for.
pub(crate) fn stylesheet(css: &str) -> std::result::Result<String, &'static str> {
    css::stylesheet(css)
}

/// The screen a page is laid out for. A diagram keeps the fixed canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    #[default]
    Diagram,
    Phone,
    Desktop,
}

/// A normalized fragment with its stylesheet and screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub html: String,
    pub css: String,
    pub preset: Preset,
}

#[cfg(test)]
impl Page {
    /// A fragment alone on the fixed diagram canvas.
    pub fn diagram(html: &str) -> Self {
        Self {
            html: html.into(),
            ..Self::default()
        }
    }
}

pub fn document(page: &Page) -> Result<String> {
    let html = normalize(&page.html).map_err(anyhow::Error::msg)?;
    let css = stylesheet(&page.css).map_err(anyhow::Error::msg)?;
    let screen = if page.preset == Preset::Diagram {
        ""
    } else {
        r#"<meta name="viewport" content="width=device-width,initial-scale=1">"#
    };
    let sheet = if css.is_empty() {
        String::new()
    } else {
        format!("<style>{css}</style>")
    };
    Ok(format!(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">{screen}<style>body{{margin:0;font:16px system-ui;color:#211938}}*{{box-sizing:border-box}}</style>{sheet}{html}"#
    ))
}
pub const MAX_PNG: usize = 5_000_000;

pub fn png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() < MAX_PNG
}

/// The text a person sees in a fragment, never its markup. Headings become the
/// title and the section list of the accessible description.
pub struct Outline {
    pub alt: String,
    pub flow: String,
}

pub(crate) fn clean(text: &str, max: usize) -> String {
    let words: Vec<_> = text
        .split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = String::new();
    for word in words {
        if out.chars().count() + word.chars().count() + 1 > max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// One plain line a person wrote for other people: no markup, no control
/// characters and nothing that reads as an address.
pub(crate) fn plain(text: &str, max: usize) -> bool {
    let lower = text.to_ascii_lowercase();
    !text.trim().is_empty()
        && text.chars().count() <= max
        && !text.contains(['<', '>', '`'])
        && !text.chars().any(char::is_control)
        && !["//", "www.", "javascript:", "data:", "file:", "mailto:"]
            .iter()
            .any(|s| lower.contains(s))
}

pub fn outline(html: &str) -> Outline {
    let mut headings: Vec<(String, String)> = Vec::new();
    let mut body: Vec<String> = Vec::new();
    let mut open: Vec<&str> = Vec::new();
    for (i, part) in html.split('<').enumerate() {
        let text = if i == 0 {
            part
        } else {
            let Some((tag, rest)) = part.split_once('>') else {
                continue;
            };
            if let Some(end) = tag.strip_prefix('/') {
                if open.last() == Some(&end) {
                    open.pop();
                }
            } else {
                let name = tag.split(' ').next().unwrap_or_default();
                if matches!(name, "h1" | "h2" | "h3" | "h4") {
                    headings.push((name.to_owned(), String::new()));
                }
                if !matches!(name, "br" | "hr") {
                    open.push(name);
                }
            }
            rest
        };
        let text = clean(text, 200);
        if text.is_empty() {
            continue;
        }
        let target = if open.iter().any(|t| matches!(*t, "h1" | "h2" | "h3" | "h4")) {
            headings.last_mut().map(|(_, t)| t)
        } else {
            None
        };
        match target {
            Some(heading) => {
                if !heading.is_empty() {
                    heading.push(' ');
                }
                heading.push_str(&text);
            }
            None => body.push(text),
        }
    }
    headings.retain(|(_, t)| !t.is_empty());
    let title = headings
        .iter()
        .find(|(l, _)| l == "h1")
        .or(headings.first())
        .map(|(_, t)| clean(t, 80))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Requested visual".into());
    let sections: Vec<_> = headings
        .iter()
        .filter(|(l, t)| l != "h1" && *t != title)
        .map(|(_, t)| t.as_str())
        .collect();
    let alt = if sections.is_empty() {
        format!("{title}. {}", body.join(" "))
    } else {
        format!(
            "{title}. {} sections: {}.",
            sections.len(),
            sections.join(", ")
        )
    };
    let mut labels = if sections.len() >= 2 {
        sections
    } else {
        headings
            .iter()
            .filter(|(name, _)| name != "h1")
            .map(|(_, t)| t.as_str())
            .chain(body.iter().map(String::as_str))
            .collect()
    };
    if labels.is_empty() {
        labels.push(&title);
    }
    let flow = labels
        .into_iter()
        .flat_map(|label| label.split(['→', '↓']))
        .map(str::trim)
        .filter(|label| !label.is_empty() && !matches!(*label, "-" | "--"))
        .take(12)
        .map(|label| {
            format!(
                "[{}]",
                label
                    .chars()
                    .filter(|c| *c != '`')
                    .take(64)
                    .collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("\n  ↓\n");
    Outline {
        flow,
        alt: clean(&alt, 1000),
    }
}

/// True when text contains an HTML element tag. Used to keep generated markup
/// out of Slack text, fallback text and stored history.
pub fn has_markup(text: &str) -> bool {
    const TAGS: [&str; 44] = [
        "pre",
        "code",
        "em",
        "div",
        "span",
        "p",
        "section",
        "main",
        "h1",
        "h2",
        "h3",
        "h4",
        "button",
        "strong",
        "ul",
        "ol",
        "li",
        "html",
        "body",
        "head",
        "style",
        "script",
        "svg",
        "img",
        "a",
        "table",
        "tr",
        "td",
        "br",
        "header",
        "footer",
        "nav",
        "iframe",
        "h5",
        "h6",
        "aside",
        "article",
        "label",
        "small",
        "thead",
        "tbody",
        "th",
        "blockquote",
        "hr",
    ];
    let lower = text.to_ascii_lowercase();
    lower.split('<').skip(1).any(|part| {
        let part = part.strip_prefix('/').unwrap_or(part);
        let name: String = part
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let after = part[name.len()..].chars().next();
        TAGS.contains(&name.as_str())
            && matches!(after, None | Some(' ' | '>' | '/' | '\n' | '\t' | '\r'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn static_only() {
        assert!(valid(
            "<div style=\"padding: 12px;color:#fff\"><h1>Hoot</h1></div>"
        ));
        for bad in [
            "<script>bad</script>",
            "<div onclick=\"x\"></div>",
            "<div style=\"background:URL(foo)\"></div>",
            "<div style=\"background:u&#114;l(foo)\"></div>",
            "<div><img></div>",
            "<p>open",
        ] {
            assert!(!valid(bad));
        }
    }
    #[test]
    fn problems_separate_unsupported_tags_from_oversize() {
        let big = format!("<div>{}</div>", "x".repeat(fragment::FRAGMENT));
        let deep = format!("{}{}", "<div>".repeat(21), "</div>".repeat(21));
        for (html, label) in [
            ("<img>", "unsupported_tag"),
            ("<script>x</script>", "unsupported_tag"),
            (big.as_str(), "oversize"),
            ("  ", "empty"),
            ("<p>open", "unbalanced"),
            ("<div onclick=\"x\"></div>", "unsupported_attribute"),
            ("<div style=\"background:url(x)\"></div>", "unsafe_style"),
            (deep.as_str(), "too_deep"),
            ("plain text", "no_markup"),
            ("<div", "unclosed_tag"),
        ] {
            assert_eq!(problem(html), Some(label), "{html}");
        }
        assert_eq!(problem("<p>ok</p>"), None);
    }
}
