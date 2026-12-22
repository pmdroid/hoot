/// The fragment, before and after normalization.
pub(crate) const FRAGMENT: usize = 16 * 1024;
const SIZE: &str = "Keep both the original and normalized fragment within 16384 bytes.";
const TAG: &str =
    "Use only the listed static elements. Use div boxes and text arrows instead of SVG.";
const BALANCE: &str = "Close each element in order. Only br and hr are void.";
const ATTR: &str =
    "Use one quoted class list and one quoted inline style per element. Omit other attributes.";
const CSS: &str = "Use simple inline colors, spacing and typography, e.g. font:14px/1.4 sans-serif. Omit functions and URLs.";
const SHEET: &str = "Use class, element, :first-child, :last-child and :nth-child selectors, the same simple declarations as inline styles, flexbox, grid and @media (min-width or max-width). Omit ids, attribute selectors, quotes, !important, variables, functions other than repeat and minmax, and URLs.";
const SHEET_SIZE: &str = "Keep the stylesheet within 8192 bytes.";
const ALT: &str =
    "Describe the picture in one plain sentence of up to 300 characters, without markup or URLs.";
const SCREEN: &str = "Set screen to phone or desktop, or leave it out for a diagram.";
const TEXT: &str = "Use plain labels without URLs, control characters or external references.";

pub(crate) fn hint(cause: &str) -> &'static str {
    match cause {
        "unsupported_tag" | "no_markup" | "empty" => TAG,
        "unbalanced" | "unclosed_tag" => BALANCE,
        "control_character" | "external_reference" => TEXT,
        "unsafe_style" => CSS,
        "unsupported_attribute" => ATTR,
        "oversize" => SIZE,
        "unsafe_stylesheet" => SHEET,
        "oversize_stylesheet" => SHEET_SIZE,
        "alt_text" => ALT,
        "screen" => SCREEN,
        "too_deep" => "Limit nesting to 20 elements.",
        _ => "Supply one html string in an object.",
    }
}

pub(crate) fn normalize(raw: &str) -> Result<String, &'static str> {
    parse(raw).map_err(hint)
}

/// Every element a fragment may hold. `br` and `hr` are void.
pub(super) fn element(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "span"
            | "p"
            | "section"
            | "main"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "article"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "button"
            | "label"
            | "strong"
            | "em"
            | "small"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "thead"
            | "tbody"
            | "tr"
            | "th"
            | "td"
            | "blockquote"
            | "br"
            | "hr"
            | "pre"
            | "code"
    )
}

fn void(name: &str) -> bool {
    matches!(name, "br" | "hr")
}

/// The canonical class list and inline style of one opening tag.
fn attributes(mut rest: &str) -> Result<(Option<String>, Option<String>), &'static str> {
    let mut css = None;
    let mut class = None;
    while !rest.trim().is_empty() {
        if !rest.starts_with(char::is_whitespace) {
            return Err("unsupported_attribute");
        }
        let (key, raw) = rest.split_once('=').ok_or("unsupported_attribute")?;
        let raw = raw.trim_start();
        let quote = raw
            .chars()
            .next()
            .filter(|q| matches!(q, '"' | '\''))
            .ok_or("unsupported_attribute")?;
        let (value, tail) = raw[1..].split_once(quote).ok_or("unsupported_attribute")?;
        match key.trim() {
            "class"
                if class.is_none()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_- \t\r\n".contains(&b)) =>
            {
                class = Some(value.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
            }
            "style" if css.is_none() => {
                css = Some(super::css::declarations(value).ok_or("unsafe_style")?)
            }
            _ => return Err("unsupported_attribute"),
        }
        rest = tail;
    }
    Ok((class, css))
}

/// Parse a deliberately small fragment grammar. Only canonical opening tags,
/// matching closing tags and inert text reach either renderer.
pub(super) fn parse(raw: &str) -> Result<String, &'static str> {
    if raw.trim().is_empty() {
        return Err("empty");
    }
    if raw.len() > FRAGMENT {
        return Err("oversize");
    }
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err("control_character");
    }
    let mut out = String::new();
    let mut stack = Vec::new();
    let mut saw_tag = false;
    let mut input = raw.trim();
    while !input.is_empty() {
        if let Some(rest) = input.strip_prefix('<') {
            if rest.starts_with(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || matches!(c, '-' | '=' | '<')
            }) {
                out.push_str("&lt;");
                input = rest;
                continue;
            }
            let (tag, tail) = rest.split_once('>').ok_or("unclosed_tag")?;
            input = tail;
            let tag = tag.trim_end();
            if let Some(end) = tag.strip_prefix('/') {
                if stack.pop() != Some(end) {
                    return Err("unbalanced");
                }
                out.push_str(&format!("</{end}>"));
                continue;
            }
            let bare = tag.strip_suffix('/').unwrap_or(tag);
            let name = bare.split_whitespace().next().ok_or("unsupported_tag")?;
            if !element(name) {
                return Err("unsupported_tag");
            }
            if stack.len() >= 20 {
                return Err("too_deep");
            }
            if !void(name) {
                if bare != tag {
                    return Err("unbalanced");
                }
                stack.push(name);
            }
            saw_tag = true;
            out.push('<');
            out.push_str(name);
            let (class, css) = attributes(&bare[name.len()..])?;
            if let Some(class) = class.filter(|c| !c.is_empty()) {
                out.push_str(&format!(" class=\"{class}\""));
            }
            if let Some(css) = css.filter(|c| !c.is_empty()) {
                out.push_str(&format!(" style=\"{css}\""));
            }
            out.push('>');
        } else {
            let (text, tail) = input.split_at(input.find('<').unwrap_or(input.len()));
            let lower = text.to_ascii_lowercase();
            if ["//", "www.", "javascript:", "data:", "file:", "mailto:"]
                .iter()
                .any(|s| lower.contains(s))
            {
                return Err("external_reference");
            }
            for (idx, c) in text.char_indices() {
                if c == '&'
                    && !["&lt;", "&gt;", "&amp;", "&quot;", "&apos;"]
                        .iter()
                        .any(|entity| text[idx..].starts_with(entity))
                {
                    out.push_str("&amp;");
                } else {
                    out.push(c)
                }
            }
            input = tail;
        }
    }
    if out.len() > FRAGMENT {
        return Err("oversize");
    }
    if !saw_tag {
        return Err("no_markup");
    }
    if !stack.is_empty() {
        return Err("unbalanced");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{Page, document};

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
                "<div   class='card'  style = 'font:14px/1.4 sans-serif' >Box</div >",
                r#"<div class="card" style="font:14px/1.4 sans-serif">Box</div>"#,
            ),
            (
                " \n<p\tstyle = ' font: 700 16px system-ui; ' class=' a\tb '>x<=1 & y>2</p> ",
                r#"<p class="a b" style="font:700 16px system-ui">x&lt;=1 &amp; y>2</p>"#,
            ),
            (
                "<header class=''><nav>Home</nav></header><hr/><table><thead><tr><th>Plan</th></tr></thead><tbody><tr><td>Pro</td></tr></tbody></table><footer><small>Fine print</small></footer>",
                "<header><nav>Home</nav></header><hr><table><thead><tr><th>Plan</th></tr></thead><tbody><tr><td>Pro</td></tr></tbody></table><footer><small>Fine print</small></footer>",
            ),
            (
                "<div style='display:grid;grid-template-columns:repeat(2, 1fr);margin:0 auto'>A</div>",
                r#"<div style="display:grid;grid-template-columns:repeat(2, 1fr);margin:0 auto">A</div>"#,
            ),
        ] {
            assert_eq!(normalize(raw).unwrap(), expected);
            assert!(document(&Page::diagram(raw)).unwrap().ends_with(expected));
            assert_eq!(normalize(expected).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unsafe_or_oversized_fragments_with_fixed_hints() {
        for (raw, hint) in [
            ("<svg></svg>", TAG),
            ("<!-- hidden -->", TAG),
            ("<script>private</script>", TAG),
            ("<div class='box' onload='bad'></div>", ATTR),
            ("<div style='color:red' onclick='run()'></div>", ATTR),
            ("<br id='x'>", ATTR),
            ("<div class='a' class='b'></div>", ATTR),
            ("<div class='a.b'></div>", ATTR),
            ("<a href='x'>link</a>", TAG),
            ("<input>", TAG),
            ("<style>p{color:red}</style>", TAG),
            ("<div style='color:red'style='color:blue'></div>", ATTR),
            ("<p style='background:uRl(//example.org)'></p>", CSS),
            (
                "<p style='background:image-set(&quot;x&quot; 1x)'></p>",
                CSS,
            ),
            ("<p style='background:https://example.org'></p>", CSS),
            ("<p style='color:red!important'></p>", CSS),
            (r"<p style='background:u\72l(x)'></p>", CSS),
            ("<p style='font:14px/1.4 url(x)'></p>", CSS),
            ("<p style='@import x'></p>", CSS),
            ("<p style='width:999999px'></p>", CSS),
            ("<p>https://example.org</p>", TEXT),
            ("<p><em></p></em>", BALANCE),
            ("<div>\0</div>", TEXT),
        ] {
            assert_eq!(normalize(raw).unwrap_err(), hint);
            assert!(document(&Page::diagram(raw)).is_err());
        }
        let nested = |n| format!("{}{}", "<p>".repeat(n), "</p>".repeat(n));
        assert!(normalize(&nested(20)).is_ok());
        assert!(normalize(&nested(21)).is_err());
        let full = format!("<p>{}</p>", "x".repeat(FRAGMENT - 7));
        assert!(normalize(&full).is_ok());
        assert_eq!(normalize(&format!("{full}→")).unwrap_err(), SIZE);
        assert_eq!(normalize(&full.replace('x', "<")).unwrap_err(), SIZE);
    }
}
