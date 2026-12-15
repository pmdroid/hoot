const SIZE: &str = "Keep both the original and normalized fragment within 2400 bytes.";
const TAG: &str =
    "Use only the listed static elements. Use div boxes and text arrows instead of SVG.";
const BALANCE: &str = "Close each element in order. Only br is void.";
const ATTR: &str = "Use one quoted inline style per element. Omit other attributes.";
const CSS: &str = "Use simple inline colors, spacing and typography, e.g. font:14px/1.4 sans-serif. Omit functions and URLs.";
const TEXT: &str = "Use plain labels without URLs, control characters or external references.";

pub(crate) fn hint(cause: &str) -> &'static str {
    match cause {
        "unsupported_tag" | "no_markup" | "empty" => TAG,
        "unbalanced" | "unclosed_tag" => BALANCE,
        "control_character" | "external_reference" => TEXT,
        "unsafe_style" => CSS,
        "unsupported_attribute" => ATTR,
        "oversize" => SIZE,
        "too_deep" => "Limit nesting to 20 elements.",
        _ => "Supply one html string in an object.",
    }
}

pub(crate) fn normalize(raw: &str) -> Result<String, &'static str> {
    parse(raw).map_err(hint)
}

fn length(value: &str) -> bool {
    value == "0"
        || value
            .strip_suffix("px")
            .is_some_and(|n| n.parse::<u16>().is_ok_and(|v| v <= 1200))
        || value
            .strip_suffix('%')
            .is_some_and(|n| n.parse::<u8>().is_ok_and(|v| v <= 100))
}

fn color(value: &str) -> bool {
    matches!(
        value,
        "transparent"
            | "black"
            | "white"
            | "gray"
            | "grey"
            | "red"
            | "green"
            | "blue"
            | "purple"
            | "orange"
            | "yellow"
            | "navy"
            | "teal"
    ) || value.strip_prefix('#').is_some_and(|s| {
        matches!(s.len(), 3 | 4 | 6 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn family(value: &str) -> bool {
    matches!(
        value,
        "system-ui" | "sans-serif" | "serif" | "monospace" | "arial"
    )
}
fn weight(value: &str) -> bool {
    matches!(
        value,
        "normal" | "bold" | "100" | "200" | "300" | "400" | "500" | "600" | "700" | "800" | "900"
    )
}
fn font_size(value: &str) -> bool {
    value
        .strip_suffix("px")
        .is_some_and(|n| n.parse::<u8>().is_ok_and(|v| (1..=128).contains(&v)))
}
fn leading(value: &str) -> bool {
    font_size(value) || value.parse::<f32>().is_ok_and(|v| (0.5..=4.).contains(&v))
}
fn declaration(key: &str, value: &str) -> bool {
    let words: Vec<_> = value.split_ascii_whitespace().collect();
    match key {
        "display" => matches!(
            value,
            "flex" | "block" | "inline" | "inline-block" | "inline-flex" | "grid"
        ),
        "flex-direction" => matches!(value, "row" | "column"),
        "flex-wrap" => matches!(value, "wrap" | "nowrap"),
        "flex" => matches!(value, "1" | "auto" | "none"),
        "align-items" | "justify-content" => matches!(
            value,
            "center"
                | "flex-start"
                | "flex-end"
                | "stretch"
                | "space-between"
                | "space-around"
                | "space-evenly"
        ),
        "text-align" => matches!(value, "center" | "left" | "right"),
        "color" | "background" | "background-color" | "border-color" => color(value),
        "border" | "border-top" | "border-bottom" | "border-left" | "border-right" => {
            match words.as_slice() {
                ["none" | "0"] => true,
                [width, "solid" | "dashed" | "dotted", rest @ ..] => {
                    length(width) && (rest.is_empty() || rest.len() == 1 && color(rest[0]))
                }
                _ => false,
            }
        }
        "border-radius" | "padding" | "margin" | "gap" => {
            (1..=4).contains(&words.len()) && words.iter().all(|v| length(v))
        }
        "height" | "width" | "max-width" | "min-width" | "max-height" | "min-height"
        | "margin-top" | "margin-bottom" | "margin-left" | "margin-right" | "padding-top"
        | "padding-bottom" | "padding-left" | "padding-right" => length(value),
        "font-size" => font_size(value),
        "font-weight" => weight(value),
        "font-family" => family(value),
        "line-height" => leading(value),
        "font" => {
            let parts = match words.as_slice() {
                [w, tail @ ..] if weight(w) => tail,
                other => other,
            };
            matches!(parts, [size, face] if family(face) && size.split_once('/').map_or_else(||font_size(size),|(s,l)|font_size(s)&&leading(l)))
        }
        _ => false,
    }
}

fn style(raw: &str) -> Result<String, &'static str> {
    let mut rules = Vec::new();
    for rule in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, value) = rule.split_once(':').ok_or("unsafe_style")?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .-#%/".contains(&b))
            || !declaration(&key, &value.to_ascii_lowercase())
        {
            return Err("unsafe_style");
        }
        rules.push(format!("{key}:{value}"));
    }
    Ok(rules.join(";"))
}

fn attributes(mut rest: &str) -> Result<Option<String>, &'static str> {
    let mut css = None;
    let mut class = false;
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
                if !class
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_- \t\r\n".contains(&b)) =>
            {
                class = true
            }
            "style" if css.is_none() => css = Some(style(value)?),
            _ => return Err("unsupported_attribute"),
        }
        rest = tail;
    }
    Ok(css)
}

/// Parse a deliberately small fragment grammar. Only canonical opening tags,
/// matching closing tags and inert text reach either renderer.
pub(super) fn parse(raw: &str) -> Result<String, &'static str> {
    if raw.trim().is_empty() {
        return Err("empty");
    }
    if raw.len() > 2400 {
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
                return Err("unsupported_tag");
            }
            if stack.len() >= 20 {
                return Err("too_deep");
            }
            if name != "br" {
                if bare != tag {
                    return Err("unbalanced");
                }
                stack.push(name);
            }
            saw_tag = true;
            out.push('<');
            out.push_str(name);
            if let Some(css) = attributes(&bare[name.len()..])?
                && !css.is_empty()
            {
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
    if out.len() > 2400 {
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
    use crate::artifacts::document;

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
            (
                " \n<p\tstyle = ' font: 700 16px system-ui; ' class='a b'>x<=1 & y>2</p> ",
                r#"<p style="font:700 16px system-ui">x&lt;=1 &amp; y>2</p>"#,
            ),
        ] {
            assert_eq!(normalize(raw).unwrap(), expected);
            assert!(document(raw).unwrap().ends_with(expected));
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
            assert!(document(raw).is_err());
        }
        let nested = |n| format!("{}{}", "<p>".repeat(n), "</p>".repeat(n));
        assert!(normalize(&nested(20)).is_ok());
        assert!(normalize(&nested(21)).is_err());
        let full = format!("<p>{}</p>", "x".repeat(2393));
        assert!(normalize(&full).is_ok());
        assert_eq!(normalize(&format!("{full}→")).unwrap_err(), SIZE);
        assert_eq!(normalize(&full.replace('x', "<")).unwrap_err(), SIZE);
    }
}
