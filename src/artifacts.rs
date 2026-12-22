//! Static fragments only. No URL, script, file path or browser flag from a tool.
use anyhow::{Result, ensure};

mod browser;
mod css;
mod fragment;
pub use browser::Chromium;
pub(crate) use fragment::{hint, normalize};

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

impl Preset {
    pub(crate) fn named(name: Option<&str>) -> Option<Self> {
        Some(match name {
            None => Self::Diagram,
            Some("phone") => Self::Phone,
            Some("desktop") => Self::Desktop,
            Some(_) => return None,
        })
    }
    /// The name `named` reads back. A diagram has none.
    pub(crate) fn name(self) -> Option<&'static str> {
        match self {
            Self::Diagram => None,
            Self::Phone => Some("phone"),
            Self::Desktop => Some("desktop"),
        }
    }
    /// Width and height in CSS pixels.
    pub fn size(self) -> (u32, u32) {
        match self {
            Self::Diagram => (1200, 900),
            Self::Phone => (390, 844),
            Self::Desktop => (1440, 900),
        }
    }
    /// Device pixels per CSS pixel in the picture.
    pub fn scale(self) -> u32 {
        if self == Self::Phone { 2 } else { 1 }
    }
    /// The tallest picture, in CSS pixels. A diagram is one screen. A page
    /// is captured whole up to three screens, which keeps every picture
    /// under four million pixels.
    pub fn tallest(self) -> u32 {
        match self {
            Self::Diagram => 900,
            Self::Phone => 3 * 844,
            Self::Desktop => 3 * 900,
        }
    }
}

/// A normalized fragment with its stylesheet and screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub html: String,
    pub css: String,
    pub preset: Preset,
}

impl Page {
    /// A fragment alone on the fixed diagram canvas.
    pub fn diagram(html: &str) -> Self {
        Self {
            html: html.into(),
            ..Self::default()
        }
    }
}

/// What the browser measured, in CSS pixels. Numbers only: nothing from the
/// page's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub preset: Preset,
    pub page_width: u32,
    pub page_height: u32,
}

impl Facts {
    /// Content runs past the right edge of the screen.
    pub fn overflows(&self) -> bool {
        self.page_width > self.preset.size().0
    }
    /// The page is taller than the picture, so its end is not shown.
    pub fn cut_off(&self) -> bool {
        self.page_height > self.preset.tallest()
    }
    pub(crate) fn report(&self) -> Value {
        let (width, height) = self.preset.size();
        json!({
            "screen": format!("{width}x{height}"),
            "page_width": self.page_width,
            "page_height": self.page_height,
            "overflows_sideways": self.overflows(),
            "taller_than_screen": self.page_height > height,
            "cut_off_in_picture": self.cut_off(),
        })
    }
}

/// One render: the picture and, from a real browser, what it measured.
pub struct Shot {
    pub png: Vec<u8>,
    pub facts: Option<Facts>,
}

impl std::fmt::Debug for Shot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the picture itself.
        f.debug_struct("Shot")
            .field("png_bytes", &self.png.len())
            .field("facts", &self.facts)
            .finish()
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
    async fn render(&self, page: &Page) -> Result<Shot>;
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

/// Width and height from a PNG's header.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let field = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    (png(bytes) && bytes.get(12..16) == Some(b"IHDR")).then_some((field(16)?, field(20)?))
}

/// The text a person sees in a fragment, never its markup. Headings become the
/// title and the section list of the accessible description.
pub struct Outline {
    pub title: String,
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
        title,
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
    #[tokio::test]
    async fn screenshot() {
        if std::env::var_os("HOOT_TEST_RENDER").is_none() {
            return;
        }
        // The real browser at /usr/bin/chromium, under every limit.
        let browser = Chromium::default();
        assert_eq!(browser.check().await, Ok(()));
        assert!(browser.available());
        let pages = ["<h1>Hello</h1>", "<p>Again</p>"].map(Page::diagram);
        let (one, two) = tokio::join!(browser.render(&pages[0]), browser.render(&pages[1]));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(one.png.len() > 1000 && two.png.len() > 1000);
        // A diagram fits its fixed canvas.
        let facts = one.facts.unwrap();
        assert_eq!((facts.page_width, facts.page_height), (1200, 900));
        assert!(!facts.overflows() && !facts.cut_off());

        // A phone page: the media query applies at 390 pixels, the wide box
        // runs past the right edge, and the picture holds the whole page at
        // two device pixels per pixel.
        let phone = Page {
            html: "<main class='page'><div class='wide'>Wide</div><div class='tall'>Tall</div></main>".into(),
            css: ".wide{width:600px}.tall{height:100px}@media (max-width:400px){.tall{height:1000px}}".into(),
            preset: Preset::Phone,
        };
        let shot = browser.render(&phone).await.unwrap();
        let facts = shot.facts.unwrap();
        assert_eq!(facts.page_width, 600);
        assert!((1000..1200).contains(&facts.page_height), "{facts:?}");
        assert!(facts.overflows() && !facts.cut_off());
        assert_eq!(dimensions(&shot.png), Some((780, 2 * facts.page_height)));

        // A one-screen dashboard can exceed the old fragment limit without
        // crossing the current sandbox bounds or requiring scripts or URLs.
        let html = include_str!("../tests/fixtures/hoot-mock-preview.html");
        let css = include_str!("../tests/fixtures/hoot-mock-preview.css");
        assert!(html.len() > 2_400);
        let preview = Page {
            html: normalize(html).unwrap(),
            css: stylesheet(css).unwrap(),
            preset: Preset::Desktop,
        };
        let shot = browser.render(&preview).await.unwrap();
        let facts = shot.facts.unwrap();
        assert_eq!(dimensions(&shot.png), Some((1440, 900)));
        assert!(!facts.overflows() && !facts.cut_off());

        // A desktop page longer than three screens is cut off, and says so.
        let long = Page {
            html: "<div class='tall'>Long</div>".into(),
            css: ".tall{height:3000px}".into(),
            preset: Preset::Desktop,
        };
        let shot = browser.render(&long).await.unwrap();
        let facts = shot.facts.unwrap();
        assert_eq!(facts.page_height, 3000);
        assert!(facts.cut_off() && !facts.overflows());
        assert_eq!(dimensions(&shot.png), Some((1440, 2700)));
    }
}
