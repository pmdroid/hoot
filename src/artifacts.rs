//! Static fragments only. No URL, script, file path or browser flag from a tool.
use anyhow::{Result, ensure};

mod browser;
mod fragment;
pub use browser::Chromium;
pub(crate) use fragment::{hint, normalize};

pub fn problem(html: &str) -> Option<&'static str> {
    fragment::parse(html).err()
}

pub fn valid(html: &str) -> bool {
    problem(html).is_none()
}
pub fn document(html: &str) -> Result<String> {
    let html = normalize(html).map_err(anyhow::Error::msg)?;
    Ok(format!(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><style>body{{margin:0;font:16px system-ui;color:#211938}}*{{box-sizing:border-box}}</style>{html}"#
    ))
}
struct Temp(std::path::PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

// Chromium's private debugging pipe uses descriptors 3 and 4. No listening
// socket, navigation, script evaluation or filesystem access from the document.
struct Pipe {
    input: tokio::process::ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
    seq: u32,
    session: Option<String>,
}
impl Pipe {
    async fn send(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let mut msg = json!({"id":self.seq,"method":method,"params":params});
        if let Some(session) = &self.session {
            msg["sessionId"] = json!(session)
        }
        let mut request = serde_json::to_vec(&msg)?;
        request.push(0);
        self.input.write_all(&request).await?;
        loop {
            let mut buf = vec![];
            (&mut self.output)
                .take(8_000_000)
                .read_until(0, &mut buf)
                .await?;
            ensure!(buf.pop() == Some(0), "invalid renderer response");
            let reply: Value = serde_json::from_slice(&buf)?;
            if reply["id"] == self.seq {
                ensure!(reply["error"].is_null(), "renderer command failed");
                return Ok(reply["result"].clone());
            }
        }
    }
}
/// The browser is replaceable in tests. Callers validate every result with
/// [`png`] before keeping it, so a renderer can never supply other content.
#[async_trait::async_trait]
pub trait Renderer: Send + Sync {
    async fn render(&self, html: &str) -> Result<Vec<u8>>;
    /// Test the renderer's sandbox. Run once at start-up; the answer is the
    /// fixed reason a host cannot render.
    async fn check(&self) -> std::result::Result<(), &'static str> {
        Ok(())
    }
    /// The last known answer of [`Renderer::check`], without waiting.
    fn available(&self) -> bool {
        true
    }
}

pub const MAX_PNG: usize = 5_000_000;

pub fn png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() < MAX_PNG
}

/// The text a person sees in a fragment, never its markup. Headings become the
/// title and the section list of the accessible description.
pub struct Outline {
    pub title: String,
    pub alt: String,
    pub flow: String,
}

fn clean(text: &str, max: usize) -> String {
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
                if name != "br" {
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
        title,
    }
}

/// True when text contains an HTML element tag. Used to keep generated markup
/// out of Slack text, fallback text and stored history.
pub fn has_markup(text: &str) -> bool {
    const TAGS: [&str; 33] = [
        "pre", "code", "em", "div", "span", "p", "section", "main", "h1", "h2", "h3", "h4",
        "button", "strong", "ul", "ol", "li", "html", "body", "head", "style", "script", "svg",
        "img", "a", "table", "tr", "td", "br", "header", "footer", "nav", "iframe",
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
        let big = format!("<div>{}</div>", "x".repeat(2400));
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
    #[tokio::test]
    async fn screenshot() {
        if std::env::var_os("HOOT_TEST_RENDER").is_none() {
            return;
        }
        // The real browser at /usr/bin/chromium, under every limit.
        let browser = Chromium::default();
        assert_eq!(browser.check().await, Ok(()));
        assert!(browser.available());
        let (one, two) = tokio::join!(
            browser.render("<h1>Hello</h1>"),
            browser.render("<p>Again</p>")
        );
        assert!(one.unwrap().len() > 1000);
        assert!(two.unwrap().len() > 1000);
    }
}
