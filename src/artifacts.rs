//! Static fragments only. No URL, script, file path or browser flag from a tool.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{os::unix::fs::DirBuilderExt, process::Stdio, time::Duration};

pub fn valid(html: &str) -> bool {
    problem(html).is_none()
}

/// Why a fragment is refused, as a fixed label for logs and corrections.
/// `oversize` is only about length; a tag outside the list is
/// `unsupported_tag`, never folded into another class.
pub fn problem(html: &str) -> Option<&'static str> {
    if html.trim().is_empty() {
        return Some("empty");
    }
    if html.len() > 2400 {
        return Some("oversize");
    }
    if html.contains('\0') {
        return Some("control_character");
    }
    let mut stack = Vec::new();
    for part in html.split('<').skip(1) {
        let Some((tag, _)) = part.split_once('>') else {
            return Some("unclosed_tag");
        };
        if let Some(end) = tag.strip_prefix('/') {
            if stack.pop() != Some(end) {
                return Some("unbalanced");
            }
            continue;
        }
        let (name, style) = tag.split_once(' ').unwrap_or((tag, ""));
        if !matches!(
            name,
            "div"
                | "span"
                | "p"
                | "section"
                | "main"
                | "h1"
                | "h2"
                | "h3"
                | "button"
                | "strong"
                | "ul"
                | "li"
        ) {
            return Some("unsupported_tag");
        }
        if stack.len() >= 20 {
            return Some("too_deep");
        }
        if !style.is_empty() {
            let Some(css) = style
                .strip_prefix("style=\"")
                .and_then(|s| s.strip_suffix('"'))
            else {
                return Some("unsupported_attribute");
            };
            if !css
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" .-:#%,;()".contains(&c))
                || css.to_ascii_lowercase().contains("url")
            {
                return Some("unsafe_style");
            }
        }
        stack.push(name)
    }
    if !stack.is_empty() {
        return Some("unbalanced");
    }
    (!html.contains('<')).then_some("no_markup")
}
pub fn document(html: &str) -> Result<String> {
    ensure!(valid(html), "invalid fragment");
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
use anyhow::Context;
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
}

/// Headless Chromium behind a private debugging pipe.
pub struct Chromium;

#[async_trait::async_trait]
impl Renderer for Chromium {
    async fn render(&self, html: &str) -> Result<Vec<u8>> {
        render(html).await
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
                if matches!(name, "h1" | "h2" | "h3") {
                    headings.push((name.to_owned(), String::new()));
                }
                open.push(name);
            }
            rest
        };
        let text = clean(text, 200);
        if text.is_empty() {
            continue;
        }
        let target = if open.iter().any(|t| matches!(*t, "h1" | "h2" | "h3")) {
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
    Outline {
        alt: clean(&alt, 1000),
        title,
    }
}

/// True when text contains an HTML element tag. Used to keep generated markup
/// out of Slack text, fallback text and stored history.
pub fn has_markup(text: &str) -> bool {
    const TAGS: [&str; 30] = [
        "div", "span", "p", "section", "main", "h1", "h2", "h3", "h4", "button", "strong", "ul",
        "ol", "li", "html", "body", "head", "style", "script", "svg", "img", "a", "table", "tr",
        "td", "br", "header", "footer", "nav", "iframe",
    ];
    let lower = text.to_ascii_lowercase();
    lower.split('<').skip(1).any(|part| {
        let part = part.strip_prefix('/').unwrap_or(part);
        let name: String = part
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let after = part[name.len()..].chars().next();
        TAGS.contains(&name.as_str()) && matches!(after, None | Some(' ' | '>' | '/' | '\n' | '\t'))
    })
}

pub async fn render(html: &str) -> Result<Vec<u8>> {
    let doc = document(html)?;
    tokio::time::timeout(Duration::from_secs(15), capture(doc)).await?
}
async fn capture(doc: String) -> Result<Vec<u8>> {
    let path = std::env::temp_dir().join(format!("hoot-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new().mode(0o700).create(&path)?;
    let tmp = Temp(path);
    // Fixed descriptor wiring only. HTML travels as JSON after launch.
    let mut child=tokio::process::Command::new("/bin/sh")
 .args(["-c",r#"exec /usr/bin/chromium --remote-debugging-pipe --headless --no-startup-window --disable-background-networking --disable-component-update --disable-dev-shm-usage --no-first-run --user-data-dir="$HOME/profile" 3<&0 4>&1 </dev/null >/dev/null"#])
 .env_clear().env("PATH","/usr/bin:/bin").env("HOME",&tmp.0).current_dir(&tmp.0)
 .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let mut pipe = Pipe {
        input: child.stdin.take().context("stdin")?,
        output: BufReader::new(child.stdout.take().context("stdout")?),
        seq: 0,
        session: None,
    };
    let page = pipe
        .send("Target.createTarget", json!({"url":"about:blank"}))
        .await?;
    let attached = pipe
        .send(
            "Target.attachToTarget",
            json!({"targetId":page["targetId"],"flatten":true}),
        )
        .await?;
    pipe.session = Some(attached["sessionId"].as_str().context("session")?.into());
    pipe.send(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":1200,"height":900,"deviceScaleFactor":1,"mobile":false}),
    )
    .await?;
    let frame = pipe.send("Page.getFrameTree", json!({})).await?;
    pipe.send(
        "Page.setDocumentContent",
        json!({"frameId":frame["frameTree"]["frame"]["id"],"html":doc}),
    )
    .await?;
    let shot = pipe
        .send("Page.captureScreenshot", json!({"format":"png"}))
        .await?;
    let bytes = STANDARD.decode(shot["data"].as_str().context("screenshot")?)?;
    ensure!(png(&bytes), "invalid screenshot");
    pipe.session = None;
    let _ = pipe.send("Browser.close", json!({})).await;
    child.wait().await?;
    Ok(bytes)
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
        assert!(render("<h1>Hello</h1>").await.unwrap().len() > 1000)
    }
}
