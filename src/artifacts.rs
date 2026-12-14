//! Static fragments only. No URL, script, file path or browser flag from a tool.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{os::unix::fs::DirBuilderExt, process::Stdio, time::Duration};

pub fn valid(html: &str) -> bool {
    if html.trim().is_empty() || html.len() > 2400 || html.contains('\0') {
        return false;
    }
    let mut stack = Vec::new();
    for part in html.split('<').skip(1) {
        let Some((tag, _)) = part.split_once('>') else {
            return false;
        };
        if let Some(end) = tag.strip_prefix('/') {
            if stack.pop() != Some(end) {
                return false;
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
        ) || stack.len() >= 20
        {
            return false;
        }
        if !style.is_empty() {
            let Some(css) = style
                .strip_prefix("style=\"")
                .and_then(|s| s.strip_suffix('"'))
            else {
                return false;
            };
            if !css
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" .-:#%,;()".contains(&c))
                || css.to_ascii_lowercase().contains("url")
            {
                return false;
            }
        }
        stack.push(name)
    }
    stack.is_empty() && html.contains('<')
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
    #[tokio::test]
    async fn screenshot() {
        if std::env::var_os("HOOT_TEST_RENDER").is_none() {
            return;
        }
        assert!(render("<h1>Hello</h1>").await.unwrap().len() > 1000)
    }
}
