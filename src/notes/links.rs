//! User-supplied bookmarks are inert data. These patterns never authorize HTTP.
use super::*;
use crate::broker::Registry;
use anyhow::ensure;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Link {
    pub plugin: String,
    pub label: String,
    pub url: String,
}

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

fn canonical(raw: &str) -> Option<String> {
    if raw.len() > 512
        || !raw.starts_with("https://")
        || raw
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !b":/._-".contains(&b))
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    let (host, path) = raw[8..].split_once('/')?;
    if !host.eq_ignore_ascii_case(url.host_str()?)
        || path.contains(':')
        || path.contains("..")
        || path.contains("//")
    {
        return None;
    }
    let path = path.trim_end_matches('/');
    let lower = path.to_ascii_lowercase();
    if path.is_empty()
        || [
            "token", "password", "secret", "bearer", "ghp_", "_pat_", "gho_", "ghs_", "xox", "sk-",
            "akia", "api_key", "apikey", "oauth",
        ]
        .iter()
        .any(|k| lower.contains(k))
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s.len() > 128)
    {
        return None;
    }
    Some(format!("{}/{path}", url.origin().ascii_serialization()))
}

fn matches(template: &str, url: &str, scope: Option<&serde_json::Value>) -> bool {
    if let Some(site) = scope.and_then(|s| s["site"].as_str()) {
        let Some(host) = url[8..].split('/').next() else {
            return false;
        };
        if host != site && host.strip_prefix("app.") != Some(site) {
            return false;
        }
    }
    let mut parts = url.split('/');
    template.split('/').all(|segment| {
        let Some(actual) = parts.next() else {
            return false;
        };
        let Some((prefix, field)) = segment.split_once('{') else {
            return actual == segment;
        };
        let Some(value) = actual.strip_prefix(prefix) else {
            return false;
        };
        let Some(key) = field.strip_suffix('}') else {
            return false;
        };
        !value.is_empty()
            && (key != "number" || value.bytes().all(|c| c.is_ascii_digit()))
            && scope
                .and_then(|s| s.get(key))
                .is_none_or(|s| s.as_str().is_some_and(|v| v.eq_ignore_ascii_case(value)))
    }) && parts.next().is_none()
}

pub(crate) fn resolve(registry: &Registry, grants: Option<&[Grant]>, raw: &str) -> Option<Link> {
    let url = canonical(raw)?;
    let (host, path) = url[8..].split_once('/')?;
    let origin = format!("https://{host}");
    for d in registry.declarations() {
        // A declared API origin is eligible only on a reviewed read route.
        // Arbitrary redirect, OAuth and token endpoints are not bookmarks.
        let eligible = |template: &str| match grants {
            Some(list) => list.iter().any(|g| {
                g.approved
                    && g.operation == Access::Read
                    && g.plugin == d.plugin
                    && matches(template, &url, Some(&g.resource))
            }),
            None => matches(template, &url, None),
        };
        for (template, label) in &d.note_links {
            if eligible(template) {
                return Some(Link {
                    plugin: d.plugin.clone(),
                    label: label.clone(),
                    url,
                });
            }
        }
        if !path.is_empty()
            && d.origins.contains(&origin)
            && d.operations.values().any(|op| {
                op.access == crate::broker::manifest::Access::Read
                    && op.method == "GET"
                    && op.origin == origin
                    && eligible(&format!("{origin}{}", op.route))
            })
        {
            return Some(Link {
                plugin: d.plugin.clone(),
                label: format!("{} reference", d.plugin),
                url,
            });
        }
    }
    None
}

impl Link {
    pub fn active(&self, registry: &Registry, grants: Option<&[Grant]>) -> bool {
        resolve(registry, grants, &self.url).as_ref() == Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_links_require_approved_routes_and_scope() {
        let r = Registry::bundled();
        let grant = Grant {
            plugin: "github".into(),
            connection: "shared".into(),
            approved: true,
            operation: Access::Read,
            resource: serde_json::json!({"owner":"example","repo":"cli"}),
            revision: 1,
            capabilities: vec![],
        };
        let grants = [grant];
        let check = |s| resolve(&r, Some(&grants), s);
        let good = "https://github.com/example/cli/pull/123";
        assert_eq!(
            check("https://GITHUB.com/example/cli/pull/123/")
                .unwrap()
                .url,
            good
        );
        assert!(resolve(&r, Some(&[]), good).is_none());
        for bad in [
            "http://github.com/example/cli",
            "https://github.com/bad/cli",
            "https://github.com/example/other",
            "https://github.com@example.net/example/cli",
            "https://u@github.com/example/cli",
            "https://github.com/example/cli?token=x",
            "https://github.com/example/cli#secret",
            "https://github.com/example/%2f",
            "https://github.com/example/cli/pull/notanumber",
            "https://github.com/example/cli/../cli",
            "https://bit.ly/x",
            "data:text/plain,x",
            "javascript:alert(1)",
        ] {
            assert!(check(bad).is_none(), "{bad}");
        }
        assert!(
            resolve(
                &r,
                None,
                "https://app.datadoghq.com/dashboard/abc-123/latency"
            )
            .is_some()
        );
        assert!(resolve(&r, None, "https://linear.app/example/issue/PAS-123").is_some());
    }
}
