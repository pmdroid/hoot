//! User-supplied bookmarks are inert data. These patterns never authorize HTTP.
use anyhow::ensure;

pub(crate) fn validate(template: &str, label: &str) -> anyhow::Result<()> {
    let (host, path) = template
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
        .ok_or_else(|| anyhow::anyhow!("invalid note link"))?;
    crate::broker::manifest::origin(&format!("https://{host}"))?;
    ensure!(
        template.len() <= 384
            && label.len() <= 60
            && label
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" -".contains(&c)),
        "invalid note label"
    );
    for segment in path.split('/') {
        let (literal, key) = segment.split_once('{').unwrap_or((segment, ""));
        ensure!(
            !segment.is_empty()
                && literal
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                && (!segment.contains('{')
                    || key
                        .strip_suffix('}')
                        .is_some_and(|k| !k.is_empty()
                            && k.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'))),
            "invalid note path"
        );
    }
    Ok(())
}
