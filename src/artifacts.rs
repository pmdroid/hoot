//! Static fragments only. No URL, script, file path or browser flag from a tool.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{os::unix::fs::DirBuilderExt, process::Stdio, time::Duration};

/// Only fixed codes leave the validator. Rebuild tags so tolerated syntax
/// (including ignored classes) never reaches the browser verbatim.
pub(crate) fn normalize(mut html: &str) -> Result<String, &'static str> {
    if html.len() > 2400 {
        return Err("too_large");
    }
    if html.contains('\0') {
        return Err("invalid_text");
    }
    let mut out = String::with_capacity(html.len());
    let mut stack = Vec::new();
    let mut has_tag = false;
    while let Some((text, rest)) = html.split_once('<') {
        out.push_str(text);
        if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?')) {
            out.push_str("&lt;");
            html = rest;
            continue;
        }
        let (tag, tail) = rest.split_once('>').ok_or("unbalanced_tags")?;
        html = tail;
        let tag = tag.trim_end();
        if let Some(end) = tag.strip_prefix('/') {
            if stack.pop() != Some(end) {
                return Err("unbalanced_tags");
            }
            out.push_str("</");
            out.push_str(end);
            out.push('>');
            continue;
        }
        let tag = match tag.strip_suffix('/') {
            Some(t) if t.trim_end() == "br" => "br",
            _ => tag,
        };
        let (name, mut attrs) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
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
                | "h4"
                | "button"
                | "strong"
                | "ul"
                | "ol"
                | "li"
                | "br"
                | "em"
                | "pre"
                | "code"
        ) {
            return Err("disallowed_tag");
        }
        if stack.len() >= 20 {
            return Err("too_deep");
        }
        has_tag = true;
        if name != "br" {
            stack.push(name);
        }
        out.push('<');
        out.push_str(name);
        let mut styled = false;
        while !attrs.trim_start().is_empty() {
            let (key, value) = attrs
                .trim_start()
                .split_once('=')
                .ok_or("disallowed_attribute")?;
            let value = value.trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\''))
                .ok_or("disallowed_attribute")?;
            let (value, next) = value[1..].split_once(quote).ok_or("disallowed_attribute")?;
            if !next.is_empty() && !next.starts_with(char::is_whitespace) {
                return Err("disallowed_attribute");
            }
            attrs = next;
            match key.trim_end() {
                "class" => continue,
                "style" if !styled => styled = true,
                _ => return Err("disallowed_attribute"),
            }
            let lower = value.to_ascii_lowercase();
            if !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" .-:#%,;()/".contains(&c))
                || [
                    "url",
                    "//",
                    "http:",
                    "https:",
                    "data:",
                    "javascript:",
                    "file:",
                ]
                .iter()
                .any(|s| lower.contains(s))
            {
                return Err("disallowed_css");
            }
            out.push_str(" style=\"");
            out.push_str(value);
            out.push('"');
        }
        out.push('>');
    }
    out.push_str(html);
    if !has_tag || !stack.is_empty() {
        return Err("unbalanced_tags");
    }
    if out.len() > 2400 {
        return Err("too_large");
    }
    Ok(out)
}
pub fn document(html: &str) -> Result<String> {
    let html = normalize(html).map_err(|_| anyhow::anyhow!("invalid fragment"))?;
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
    let png = pipe
        .send("Page.captureScreenshot", json!({"format":"png"}))
        .await?;
    let bytes = STANDARD.decode(png["data"].as_str().context("screenshot")?)?;
    ensure!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() < 5_000_000,
        "invalid screenshot"
    );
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
        assert!(normalize(r#"<div style="padding: 12px;color:#fff"><h1>Hoot</h1></div>"#).is_ok());
        for bad in [
            "<script>bad</script>",
            "<div onclick=\"x\"></div>",
            "<div style=\"background:URL(foo)\"></div>",
            "<div style=\"background:u&#114;l(foo)\"></div>",
            "<div><img></div>",
            "<p>open",
        ] {
            assert!(normalize(bad).is_err());
        }
    }
    #[test]
    fn normalizes_common_diagram_fragments() {
        for (raw, expected) in [
            ("<br><br/><br />", "<br><br><br>"),
            (
                "<h4>Flow</h4><ol><li><em>Next</em></li></ol>",
                "<h4>Flow</h4><ol><li><em>Next</em></li></ol>",
            ),
            (
                "<pre><code>a < b <- c</code></pre>",
                "<pre><code>a &lt; b &lt;- c</code></pre>",
            ),
            (
                "<div   class='ignored'  style = 'font:14px/1.4 sans-serif' >Box</div >",
                r#"<div style="font:14px/1.4 sans-serif">Box</div>"#,
            ),
        ] {
            assert_eq!(normalize(raw).unwrap(), expected);
            assert!(document(raw).unwrap().ends_with(expected));
            assert_eq!(normalize(expected).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unsafe_or_oversized_fragments_with_fixed_codes() {
        for (raw, reason) in [
            ("<svg></svg>", "disallowed_tag"),
            ("<table></table>", "disallowed_tag"),
            ("<!-- hidden -->", "disallowed_tag"),
            (
                "<div class='box' onload='bad'></div>",
                "disallowed_attribute",
            ),
            (
                "<div style='color:red' onclick='run()'></div>",
                "disallowed_attribute",
            ),
            ("<br id='x'>", "disallowed_attribute"),
            (
                "<div style='background:uRl(//example.org)'></div>",
                "disallowed_css",
            ),
            (
                "<div style='background:https://example.org'></div>",
                "disallowed_css",
            ),
            ("<div style='color:red!important'></div>", "disallowed_css"),
            ("<p><em></p></em>", "unbalanced_tags"),
            ("<div>\0</div>", "invalid_text"),
        ] {
            assert_eq!(normalize(raw).unwrap_err(), reason, "{raw}");
            assert!(document(raw).is_err());
        }
        let nested = |n| format!("{}{}", "<p>".repeat(n), "</p>".repeat(n));
        assert!(normalize(&nested(20)).is_ok());
        assert_eq!(normalize(&nested(21)).unwrap_err(), "too_deep");
        let full = format!("<p>{}</p>", "x".repeat(2393));
        assert!(normalize(&full).is_ok());
        assert_eq!(normalize(&format!("{full}→")).unwrap_err(), "too_large");
        assert_eq!(normalize(&full.replace('x', "<")).unwrap_err(), "too_large");
    }

    #[tokio::test]
    async fn screenshot() {
        if std::env::var_os("HOOT_TEST_RENDER").is_none() {
            return;
        }
        let html = "<div class='flow' style='display:flex;gap:8px'><div>Input</div>→<div>Check<br/>Done</div></div>";
        assert!(render(html).await.unwrap().len() > 1000)
    }
}
