//! The one CSS grammar, for inline styles and for the page stylesheet. Every
//! property and value is matched against a fixed list, so no URL, escape,
//! custom property, at-rule other than `@media` or function other than the
//! two grid track helpers reaches the browser or the downloaded file.

/// The page stylesheet, before and after normalization.
pub(crate) const STYLESHEET: usize = 8 * 1024;
const RULES: usize = 300;
const SELECTORS: usize = 20;
const COMPOUNDS: usize = 8;

/// A plain decimal: up to four digits, up to three decimals, no exponent.
fn number(value: &str, max: f32) -> bool {
    let (whole, part) = match value.split_once('.') {
        Some((whole, part)) => (whole, Some(part)),
        None => (value, None),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    whole.len() <= 4
        && digits(whole)
        && part.is_none_or(|p| (1..=3).contains(&p.len()) && digits(p))
        && (!whole.is_empty() || part.is_some())
        && value.parse::<f32>().is_ok_and(|n| n <= max)
}

fn integer(value: &str, min: i32, max: i32) -> bool {
    value.len() <= 5
        && value.parse::<i32>().is_ok_and(|n| (min..=max).contains(&n))
        && !value.starts_with('+')
}

fn length(value: &str) -> bool {
    value == "0"
        || [
            ("px", 4000.),
            ("%", 400.),
            ("rem", 100.),
            ("em", 100.),
            ("vh", 100.),
            ("vw", 100.),
            ("ch", 200.),
        ]
        .iter()
        .any(|(unit, max)| value.strip_suffix(unit).is_some_and(|n| number(n, *max)))
}

/// A length that may point the other way, for offsets and margins.
fn offset(value: &str) -> bool {
    length(value.strip_prefix('-').unwrap_or(value))
}

fn color(value: &str) -> bool {
    matches!(
        value,
        "transparent"
            | "currentcolor"
            | "black"
            | "white"
            | "gray"
            | "grey"
            | "silver"
            | "lightgray"
            | "lightgrey"
            | "darkgray"
            | "darkgrey"
            | "whitesmoke"
            | "red"
            | "green"
            | "blue"
            | "purple"
            | "orange"
            | "yellow"
            | "navy"
            | "teal"
            | "pink"
            | "brown"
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
        || ["rem", "em"].iter().any(|unit| {
            value
                .strip_suffix(unit)
                .is_some_and(|n| number(n, 8.) && n.parse::<f32>().is_ok_and(|v| v >= 0.25))
        })
}
fn leading(value: &str) -> bool {
    font_size(value) || value.parse::<f32>().is_ok_and(|v| (0.5..=4.).contains(&v))
}

fn sized(value: &str) -> bool {
    length(value)
        || matches!(
            value,
            "auto" | "min-content" | "max-content" | "fit-content"
        )
}

fn line(words: &[&str]) -> bool {
    match words {
        ["none" | "0"] => true,
        [width, "solid" | "dashed" | "dotted", rest @ ..] => {
            length(width) && (rest.is_empty() || rest.len() == 1 && color(rest[0]))
        }
        _ => false,
    }
}

/// `1fr`, a length or a content keyword.
fn track_size(value: &str) -> bool {
    sized(value) || value.strip_suffix("fr").is_some_and(|n| number(n, 100.))
}

/// A grid track list: sizes, `minmax(a, b)` and one level of
/// `repeat(count, tracks)`. Nothing else may use brackets.
fn tracks(value: &str) -> bool {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for c in value.chars() {
        if matches!(c, '(' | ')' | ',' | ' ') {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if c != ' ' {
                tokens.push(c.to_string());
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    fn list<'a>(mut rest: &'a [&'a str], nested: bool) -> Option<&'a [&'a str]> {
        let mut count = 0;
        loop {
            rest = match rest {
                ["minmax", "(", low, ",", high, ")", tail @ ..]
                    if track_size(low) && track_size(high) =>
                {
                    tail
                }
                ["repeat", "(", times, ",", tail @ ..]
                    if !nested
                        && (integer(times, 1, 24)
                            || matches!(*times, "auto-fill" | "auto-fit")) =>
                {
                    match list(tail, true)? {
                        [")", tail @ ..] => tail,
                        _ => return None,
                    }
                }
                [size, tail @ ..] if track_size(size) => tail,
                _ => break,
            };
            count += 1;
            if count > 24 {
                return None;
            }
        }
        (count > 0).then_some(rest)
    }
    value == "none" || list(&tokens, false).is_some_and(<[&str]>::is_empty)
}

/// `2`, `span 2`, `1 / 3`, `1 / -1` or `2 / span 3`.
fn placement(value: &str) -> bool {
    let line = |part: &str| {
        let part = part.trim();
        part == "auto"
            || part != "0" && integer(part, -24, 24)
            || part
                .strip_prefix("span ")
                .is_some_and(|n| integer(n.trim(), 1, 24))
    };
    let mut parts = value.split('/');
    parts.next().is_some_and(line) && parts.next().is_none_or(line) && parts.next().is_none()
}

fn shadow(words: &[&str]) -> bool {
    let words = match words {
        ["none"] => return true,
        ["inset", rest @ ..] => rest,
        other => other,
    };
    let lengths = match words.split_last() {
        Some((last, head)) if color(last) => head,
        _ => words,
    };
    (2..=4).contains(&lengths.len()) && lengths.iter().all(|v| offset(v))
}

fn declaration(key: &str, value: &str) -> bool {
    let words: Vec<_> = value.split_ascii_whitespace().collect();
    let each = |range: std::ops::RangeInclusive<usize>, check: fn(&str) -> bool| {
        range.contains(&words.len()) && words.iter().all(|v| check(v))
    };
    match key {
        "display" => matches!(
            value,
            "flex"
                | "block"
                | "inline"
                | "inline-block"
                | "inline-flex"
                | "grid"
                | "inline-grid"
                | "none"
        ),
        "flex-direction" => matches!(value, "row" | "column" | "row-reverse" | "column-reverse"),
        "flex-wrap" => matches!(value, "wrap" | "nowrap"),
        "flex" => match words.as_slice() {
            ["auto" | "none"] => true,
            [grow] => number(grow, 100.),
            [grow, second] => number(grow, 100.) && (number(second, 100.) || length(second)),
            [grow, shrink, basis] => {
                number(grow, 100.) && number(shrink, 100.) && (length(basis) || *basis == "auto")
            }
            _ => false,
        },
        "flex-grow" | "flex-shrink" => number(value, 100.),
        "flex-basis" => sized(value),
        "order" => integer(value, -100, 100),
        "align-items" | "align-self" | "align-content" | "justify-content" | "justify-items"
        | "justify-self" | "place-items" | "place-content" => matches!(
            value,
            "center"
                | "flex-start"
                | "flex-end"
                | "start"
                | "end"
                | "stretch"
                | "baseline"
                | "normal"
                | "space-between"
                | "space-around"
                | "space-evenly"
        ),
        "text-align" => matches!(
            value,
            "center" | "left" | "right" | "justify" | "start" | "end"
        ),
        "color" | "background" | "background-color" | "border-color" => color(value),
        "border" | "border-top" | "border-bottom" | "border-left" | "border-right" | "outline" => {
            line(&words)
        }
        "border-width" => each(1..=4, length),
        "border-style" => matches!(value, "none" | "solid" | "dashed" | "dotted"),
        "border-radius" | "padding" | "gap" => each(1..=4, length),
        "margin" | "inset" => each(1..=4, |v| offset(v) || v == "auto"),
        "row-gap" | "column-gap" | "padding-top" | "padding-bottom" | "padding-left"
        | "padding-right" => length(value),
        "height" | "width" | "min-width" | "min-height" => sized(value),
        "max-width" | "max-height" => sized(value) || value == "none",
        "margin-top" | "margin-bottom" | "margin-left" | "margin-right" | "top" | "right"
        | "bottom" | "left" => offset(value) || value == "auto",
        "position" => matches!(value, "static" | "relative" | "absolute" | "sticky"),
        "z-index" => value == "auto" || integer(value, -100, 1000),
        "overflow" | "overflow-x" | "overflow-y" => {
            matches!(value, "visible" | "hidden" | "auto" | "scroll" | "clip")
        }
        "visibility" => matches!(value, "visible" | "hidden"),
        "box-sizing" => matches!(value, "border-box" | "content-box"),
        "box-shadow" => shadow(&words),
        "opacity" => number(value, 1.),
        "font-size" => font_size(value),
        "font-weight" => weight(value),
        "font-style" => matches!(value, "normal" | "italic"),
        "font-family" => {
            let faces: Vec<_> = value.split(',').map(str::trim).collect();
            faces.len() <= 4 && faces.iter().all(|f| family(f))
        }
        "line-height" => leading(value),
        "font" => {
            let parts = match words.as_slice() {
                [w, tail @ ..] if weight(w) => tail,
                other => other,
            };
            matches!(parts, [size, face] if family(face) && size.split_once('/').map_or_else(||font_size(size),|(s,l)|font_size(s)&&leading(l)))
        }
        "letter-spacing" => value == "normal" || offset(value),
        "text-transform" => matches!(value, "none" | "uppercase" | "lowercase" | "capitalize"),
        "text-decoration" => matches!(value, "none" | "underline" | "line-through"),
        "white-space" => matches!(value, "normal" | "nowrap" | "pre" | "pre-wrap" | "pre-line"),
        "text-overflow" => matches!(value, "clip" | "ellipsis"),
        "word-break" => matches!(value, "normal" | "break-all" | "break-word"),
        "overflow-wrap" => matches!(value, "normal" | "anywhere" | "break-word"),
        "vertical-align" => matches!(value, "baseline" | "top" | "middle" | "bottom"),
        "list-style" | "list-style-type" => {
            matches!(value, "none" | "disc" | "circle" | "square" | "decimal")
        }
        "border-collapse" => matches!(value, "collapse" | "separate"),
        "border-spacing" => each(1..=2, length),
        "aspect-ratio" => {
            value == "auto" || {
                let mut sides = value.split('/').map(str::trim);
                sides.next().is_some_and(|n| number(n, 100.))
                    && sides.next().is_none_or(|n| number(n, 100.))
                    && sides.next().is_none()
            }
        }
        "grid-template-columns" | "grid-template-rows" | "grid-auto-columns" | "grid-auto-rows" => {
            tracks(value)
        }
        "grid-column" | "grid-row" => placement(value),
        "grid-auto-flow" => matches!(
            value,
            "row" | "column" | "dense" | "row dense" | "column dense"
        ),
        _ => false,
    }
}

/// Canonical `key:value` pairs joined by `;`, or nothing when any pair is
/// outside the grammar.
pub(super) fn declarations(raw: &str) -> Option<String> {
    let mut rules = Vec::new();
    for rule in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, value) = rule.split_once(':')?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .-#%/(),".contains(&b))
            || !declaration(&key, &value.to_ascii_lowercase())
        {
            return None;
        }
        rules.push(format!("{key}:{value}"));
    }
    Some(rules.join(";"))
}

fn name(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `odd`, `even`, `3`, `2n` or `2n+1`.
fn nth(value: &str) -> bool {
    let digits = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    matches!(value, "odd" | "even" | "n")
        || digits(value)
        || value.split_once('n').is_some_and(|(step, rest)| {
            (step.is_empty() || digits(step))
                && (rest.is_empty() || rest.strip_prefix('+').is_some_and(digits))
        })
}

fn pseudo(value: &str) -> bool {
    matches!(
        value,
        "first-child"
            | "last-child"
            | "only-child"
            | "first-of-type"
            | "last-of-type"
            | "hover"
            | "focus"
            | "active"
    ) || ["nth-child(", "nth-of-type(", "nth-last-child("]
        .iter()
        .any(|open| {
            value
                .strip_prefix(open)
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(nth)
        })
}

/// An element or `*`, then classes, then pseudo-classes: `li.item:last-child`.
fn compound(value: &str) -> bool {
    let (head, pseudos) = value
        .split_once(':')
        .map_or((value, None), |(h, p)| (h, Some(p)));
    let mut classes = head.split('.');
    let element = classes.next().unwrap_or_default();
    let classes: Vec<_> = classes.collect();
    (element.is_empty() && (!classes.is_empty() || pseudos.is_some())
        || element == "*"
        || element == "body"
        || super::fragment::element(element))
        && classes.iter().all(|class| name(class))
        && pseudos.is_none_or(|p| p.split(':').all(pseudo))
}

fn selector(raw: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut depth = 0;
    for c in raw.trim().chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && (c.is_ascii_whitespace() || matches!(c, '>' | '+' | '~')) {
            if !word.is_empty() {
                parts.push(std::mem::take(&mut word));
            }
            if !c.is_ascii_whitespace() {
                parts.push(c.into());
            }
        } else if !c.is_ascii_whitespace() {
            word.push(c);
        }
    }
    if depth != 0 {
        return None;
    }
    if !word.is_empty() {
        parts.push(word);
    }
    let mut out = String::new();
    let mut joined = true;
    let mut compounds = 0;
    for part in &parts {
        if matches!(part.as_str(), ">" | "+" | "~") {
            if joined {
                return None;
            }
            out.push_str(part);
            joined = true;
        } else {
            if !compound(part) {
                return None;
            }
            if !joined {
                out.push(' ');
            }
            out.push_str(part);
            joined = false;
            compounds += 1;
        }
    }
    (!joined && compounds <= COMPOUNDS).then_some(out)
}

fn selectors(raw: &str) -> Option<String> {
    let list: Vec<String> = raw.split(',').map(selector).collect::<Option<_>>()?;
    (1..=SELECTORS)
        .contains(&list.len())
        .then(|| list.join(","))
}

/// `(min-width: 600px)`, optionally after `screen`, joined by `and`.
fn media(raw: &str) -> Option<String> {
    let query = raw
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let mut parts = Vec::new();
    for (i, part) in query.split(" and ").enumerate() {
        if i == 0 && matches!(part, "screen" | "all" | "only screen") {
            parts.push(part.to_owned());
            continue;
        }
        let (feature, value) = part.strip_prefix('(')?.strip_suffix(')')?.split_once(':')?;
        let (feature, value) = (feature.trim(), value.trim());
        let known = match feature {
            "min-width" | "max-width" | "min-height" | "max-height" => length(value),
            "orientation" => matches!(value, "portrait" | "landscape"),
            _ => false,
        };
        if !known {
            return None;
        }
        parts.push(format!("({feature}:{value})"));
    }
    (parts.len() <= 4 && parts.iter().any(|p| p.starts_with('('))).then(|| parts.join(" and "))
}

fn rule(input: &str) -> Option<(String, &str)> {
    let (head, tail) = input.split_once('{')?;
    let (body, tail) = tail.split_once('}')?;
    if body.contains('{') {
        return None;
    }
    Some((
        format!("{}{{{}}}", selectors(head)?, declarations(body)?),
        tail,
    ))
}

fn rules(css: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = 0;
    let mut rest = css.trim();
    let counted = |count: &mut usize| {
        *count += 1;
        *count <= RULES
    };
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("@media") {
            let (query, tail) = after.split_once('{')?;
            out.push_str(&format!("@media {}{{", media(query)?));
            let mut inner = tail.trim_start();
            loop {
                if let Some(tail) = inner.strip_prefix('}') {
                    rest = tail.trim_start();
                    break;
                }
                let (text, tail) = rule(inner)?;
                if !counted(&mut count) {
                    return None;
                }
                out.push_str(&text);
                inner = tail.trim_start();
            }
            out.push('}');
        } else {
            let (text, tail) = rule(rest)?;
            if !counted(&mut count) {
                return None;
            }
            out.push_str(&text);
            rest = tail.trim_start();
        }
    }
    Some(out)
}

/// The canonical stylesheet: class, element and position selectors, listed
/// declarations and width or height media queries. An empty sheet is fine.
pub(super) fn stylesheet(raw: &str) -> Result<String, &'static str> {
    if raw.len() > STYLESHEET {
        return Err("oversize_stylesheet");
    }
    if raw
        .chars()
        .any(|c| (c.is_control() && !matches!(c, '\t' | '\r' | '\n')) || !c.is_ascii())
        || raw.contains(['\\', '<', '"', '\'', '!', '[', ']', '$', '&', '`', '='])
    {
        return Err("unsafe_stylesheet");
    }
    // Comments carry nothing a render needs.
    let mut css = String::new();
    let mut rest = raw;
    while let Some((before, after)) = rest.split_once("/*") {
        css.push_str(before);
        css.push(' ');
        rest = after.split_once("*/").ok_or("unsafe_stylesheet")?.1;
    }
    css.push_str(rest);
    let out = rules(&css).ok_or("unsafe_stylesheet")?;
    if out.len() > STYLESHEET {
        return Err("oversize_stylesheet");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_stylesheet_is_normalized() {
        for (raw, expected) in [
            ("", ""),
            (" /* only a note */ ", ""),
            (
                ".card { display : grid ; grid-template-columns: repeat(3, 1fr); gap: 12px }",
                ".card{display:grid;grid-template-columns:repeat(3, 1fr);gap:12px}",
            ),
            (
                "body{margin:0;background:#F5f5f5}\nmain > .row + .row , li:nth-child(2n+1){margin:0 auto}",
                "body{margin:0;background:#F5f5f5}main>.row+.row,li:nth-child(2n+1){margin:0 auto}",
            ),
            (
                "@media screen and (max-width: 600px) { .card{grid-template-columns:1fr} .nav{display:none} }",
                "@media screen and (max-width:600px){.card{grid-template-columns:1fr}.nav{display:none}}",
            ),
            (
                ".a .b{flex:1 1 0;grid-column:1 / -1;box-shadow:0 1px 3px #0003;font-family:system-ui, sans-serif}",
                ".a .b{flex:1 1 0;grid-column:1 / -1;box-shadow:0 1px 3px #0003;font-family:system-ui, sans-serif}",
            ),
            (
                ".grid{grid-template-columns:200px minmax(0, 1fr) auto;aspect-ratio:16 / 9;top:-4px}",
                ".grid{grid-template-columns:200px minmax(0, 1fr) auto;aspect-ratio:16 / 9;top:-4px}",
            ),
            (
                "button:hover,*{box-sizing:border-box}h1.title:first-child{font-size:1.5rem}",
                "button:hover,*{box-sizing:border-box}h1.title:first-child{font-size:1.5rem}",
            ),
        ] {
            assert_eq!(stylesheet(raw).as_deref(), Ok(expected), "{raw}");
            assert_eq!(stylesheet(expected).as_deref(), Ok(expected), "{expected}");
        }
    }

    #[test]
    fn nothing_outside_the_grammar_reaches_the_page() {
        for raw in [
            "@import 'x.css';",
            "@import url(x.css);",
            "@font-face{font-family:x}",
            "@media print{.a{color:red}}",
            "@media (min-width:600px){@media (max-width:900px){.a{color:red}}}",
            "@supports (display:grid){.a{color:red}}",
            ".a{background:url(x.png)}",
            ".a{background:URL(//example.org)}",
            ".a{background:image-set(x 1x)}",
            ".a{background:linear-gradient(red, blue)}",
            ".a{color:red !important}",
            ".a{color:rgb(1,2,3)}",
            ".a{width:calc(100% - 4px)}",
            ".a{width:99999px}",
            ".a{--x:1px}",
            ".a{color:var(--x)}",
            ".a{content:attr(class)}",
            ".a::before{color:red}",
            ".a:not(.b){color:red}",
            ".a:has(.b){color:red}",
            "#main{color:red}",
            "a{color:red}",
            "img{width:10px}",
            "html{color:red}",
            ".a[class]{color:red}",
            ".a{color:red",
            ".a{color:red}}",
            "{color:red}",
            ".a >{color:red}",
            "> .a{color:red}",
            ".a{color}",
            ".a{position:fixed}",
            ".a{behavior:x}",
            ".a{grid-template-columns:repeat(2, repeat(2, 1fr))}",
            ".a{grid-template-columns:repeat(999, 1fr)}",
            ".a{transition:all 1s}",
            ".a{animation:spin 1s}",
            r".a{color:\72 ed}",
            ".a{color:red}</style><p>x</p>",
            ".a{font-family:Evil}",
            "/* open",
            ".é{color:red}",
        ] {
            assert_eq!(stylesheet(raw), Err("unsafe_stylesheet"), "{raw}");
        }
        let big = format!(".a{{color:red}}{}", " ".repeat(STYLESHEET));
        assert_eq!(stylesheet(&big), Err("oversize_stylesheet"));
        let many = ".a{color:red}".repeat(RULES);
        assert!(stylesheet(&many).is_ok());
        assert_eq!(
            stylesheet(&format!("{many}.a{{color:red}}")),
            Err("unsafe_stylesheet")
        );
    }

    #[test]
    fn inline_styles_share_the_grammar() {
        assert_eq!(
            declarations(" Display : grid ; grid-template-columns : 1fr 2fr ").as_deref(),
            Some("display:grid;grid-template-columns:1fr 2fr")
        );
        assert_eq!(
            declarations("margin:0 auto;width:min-content").as_deref(),
            Some("margin:0 auto;width:min-content")
        );
        for bad in [
            "color:red!important",
            "background:url(x)",
            "width:999999px",
            "font:14px/1.4 url(x)",
            "@import x",
            "color",
            "margin:1px 2px 3px 4px 5px",
        ] {
            assert_eq!(declarations(bad), None, "{bad}");
        }
    }
}
