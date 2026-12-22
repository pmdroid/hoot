//! Labels for the links a scoped read returns. The reviewed approval lists
//! every link shape and its label as data, and the host renders them. No
//! plugin code runs to label a link, so rendering a reply never starts a
//! worker and never evaluates JavaScript.
use std::collections::BTreeMap;

use serde::Deserialize;

use super::Scope;
use crate::Grant;

const MAX_LINKS: usize = 16;
const MAX_TEMPLATE: usize = 384;
const MAX_LABEL: usize = 100;

/// Bytes a rendered label may contain. Slack control characters are not
/// among them, so a label can never close or extend the link markup.
fn label_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b" #._-".contains(&b)
}

/// The byte class and canonical form of one `{name}` in a link template.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    /// One host name label: 1 to 64 ASCII letters, digits or hyphens.
    Label,
    /// A positive decimal without leading zeros that fits in 64 bits.
    Number,
    /// 1 to 64 ASCII letters, digits, `.`, `_` or `-`, except `.` and `..`.
    Name,
}

impl Kind {
    fn byte(self, b: u8) -> bool {
        match self {
            Kind::Label => b.is_ascii_alphanumeric() || b == b'-',
            Kind::Number => b.is_ascii_digit(),
            Kind::Name => b.is_ascii_alphanumeric() || b"._-".contains(&b),
        }
    }

    fn accepts(self, s: &str) -> bool {
        match self {
            Kind::Label => (1..=64).contains(&s.len()),
            Kind::Number => s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s),
            Kind::Name => (1..=64).contains(&s.len()) && s != "." && s != "..",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    kind: Kind,
    /// Values of the right form that are still never a link target.
    #[serde(default)]
    not: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    link: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reviewed {
    values: BTreeMap<String, Rule>,
    links: Vec<Shape>,
}

enum Part {
    Text(String),
    Value(String),
}

fn parts(template: &str) -> Result<Vec<Part>, &'static str> {
    let mut parts = Vec::new();
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix('{') {
            let (name, tail) = tail.split_once('}').ok_or("unclosed citation value")?;
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                return Err("invalid citation value name");
            }
            parts.push(Part::Value(name.into()));
            rest = tail;
        } else {
            let (text, tail) = rest.split_at(rest.find('{').unwrap_or(rest.len()));
            if text.contains('}') {
                return Err("unopened citation value");
            }
            parts.push(Part::Text(text.into()));
            rest = tail;
        }
    }
    Ok(parts)
}

/// Reviewed link shapes for one scoped plugin, checked once when the
/// approvals load. An approval with a malformed shape does not load at all.
#[derive(Default, Deserialize)]
#[serde(try_from = "Reviewed")]
pub(crate) struct Citations {
    values: BTreeMap<String, Rule>,
    links: Vec<(Vec<Part>, Vec<Part>)>,
}

impl TryFrom<Reviewed> for Citations {
    type Error = &'static str;

    fn try_from(reviewed: Reviewed) -> Result<Self, Self::Error> {
        if reviewed.links.len() > MAX_LINKS {
            return Err("too many citation links");
        }
        let mut links = Vec::new();
        for shape in &reviewed.links {
            if shape.link.len() > MAX_TEMPLATE || shape.label.len() > MAX_LABEL {
                return Err("citation template too long");
            }
            let link = parts(&shape.link)?;
            let label = parts(&shape.label)?;
            if !matches!(link.first(), Some(Part::Text(t)) if t.starts_with("https://")) {
                return Err("citation link must be HTTPS");
            }
            let mut names = Vec::new();
            for (i, part) in link.iter().enumerate() {
                match part {
                    Part::Text(text) => {
                        if !text.bytes().all(|b| b.is_ascii_graphic())
                            || text.contains(['|', '<', '>'])
                        {
                            return Err("invalid citation link text");
                        }
                    }
                    Part::Value(name) => {
                        let rule = reviewed.values.get(name).ok_or("unknown citation value")?;
                        // A value takes the longest run of its class, so the
                        // text after it must start outside that class. This
                        // keeps every match unambiguous.
                        let bounded = match link.get(i + 1) {
                            None => true,
                            Some(Part::Text(next)) => !rule.kind.byte(next.as_bytes()[0]),
                            Some(Part::Value(_)) => false,
                        };
                        if !bounded || names.contains(&name) {
                            return Err("ambiguous citation link");
                        }
                        names.push(name);
                    }
                }
            }
            for part in &label {
                let valid = match part {
                    Part::Text(text) => text.bytes().all(label_byte),
                    Part::Value(name) => names.contains(&name),
                };
                if !valid {
                    return Err("invalid citation label");
                }
            }
            links.push((link, label));
        }
        Ok(Self {
            values: reviewed.values,
            links,
        })
    }
}

impl Citations {
    /// The label for `url` if it has exactly a reviewed shape and every scope
    /// field in it equals the grant's resource. A grant for all resources
    /// accepts any well-formed value. `url` is matched as bytes and is never
    /// decoded, so an encoded or reordered link has no label.
    fn label(&self, scope: &Scope, grant: &Grant, url: &str) -> Option<String> {
        let all = scope
            .fields
            .iter()
            .all(|key| grant.resource.get(key).and_then(|v| v.as_str()) == Some("*"));
        'links: for (link, label) in &self.links {
            let mut rest = url;
            let mut found = Vec::new();
            for part in link {
                match part {
                    Part::Text(text) => match rest.strip_prefix(text.as_str()) {
                        Some(tail) => rest = tail,
                        None => continue 'links,
                    },
                    Part::Value(name) => {
                        let rule = self.values.get(name)?;
                        let end = rest
                            .bytes()
                            .position(|b| !rule.kind.byte(b))
                            .unwrap_or(rest.len());
                        let (actual, tail) = rest.split_at(end);
                        if !rule.kind.accepts(actual)
                            || rule.not.iter().any(|n| n == actual)
                            || (!all
                                && scope.fields.contains(name)
                                && grant.resource.get(name).and_then(|v| v.as_str())
                                    != Some(actual))
                        {
                            continue 'links;
                        }
                        found.push((name, actual));
                        rest = tail;
                    }
                }
            }
            if !rest.is_empty() {
                continue;
            }
            let mut out = String::new();
            for part in label {
                out.push_str(match part {
                    Part::Text(text) => text,
                    Part::Value(name) => found.iter().find(|(n, _)| *n == name)?.1,
                });
            }
            return (out.len() <= MAX_LABEL && out.bytes().all(label_byte)).then_some(out);
        }
        None
    }
}

/// The label for a link that a scoped read can return, or `None`. The link
/// must be canonical, lie under the plugin's reviewed domain and match one
/// reviewed shape, and one of `grants` must be a live scoped read grant for
/// that plugin that covers the link's resource.
pub(crate) fn citation(url: &str, grants: &[Grant]) -> Option<String> {
    let scopes = super::approvals()
        .plugins
        .iter()
        .filter_map(|(id, approval)| approval.scoped.as_ref().map(|scope| (id.as_str(), scope)));
    citation_with_scopes(url, grants, scopes)
}

fn citation_with_scopes<'a>(
    url: &str,
    grants: &[Grant],
    scopes: impl Iterator<Item = (&'a str, &'a Scope)>,
) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.as_str() != url || url.contains(['|', '<', '>']) {
        return None;
    }
    let host = parsed.host_str()?;
    for (id, scope) in scopes {
        if !host.ends_with(&format!(".{}", scope.domain)) {
            continue;
        }
        return grants
            .iter()
            .filter(|g| g.plugin == id && scope.supports(g))
            .find_map(|g| scope.citations.label(scope, g, url));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ISSUE: &str = "https://acme.sentry.io/issues/17/?project=42&environment=prod";

    fn grant(resource: serde_json::Value, capability: &str) -> Grant {
        Grant {
            plugin: "sentry".into(),
            connection: "shared".into(),
            operation: crate::Access::Read,
            revision: 1,
            approved: true,
            resource,
            capabilities: vec!["sentry".into(), capability.into()],
        }
    }
    fn fixed() -> Grant {
        grant(
            json!({"org":"acme","project":"checkout","project_id":"42","environment":"prod"}),
            "sentry_fixed",
        )
    }
    fn all() -> Grant {
        grant(
            json!({"org":"*","project":"*","project_id":"*","environment":"*"}),
            "sentry_all",
        )
    }
    fn scope() -> &'static Scope {
        static FIXTURE: std::sync::OnceLock<Scope> = std::sync::OnceLock::new();
        FIXTURE.get_or_init(|| serde_json::from_str(include_str!("citation-fixture.json")).unwrap())
    }

    fn label_from_grants(url: &str, grants: &[Grant]) -> Option<String> {
        citation_with_scopes(url, grants, std::iter::once(("sentry", scope())))
    }

    fn label(url: &str, grant: &Grant) -> Option<String> {
        label_from_grants(url, std::slice::from_ref(grant))
    }

    #[test]
    fn reviewed_shapes_get_their_labels() {
        let u64_max =
            "https://acme.sentry.io/issues/18446744073709551615/?project=42&environment=prod";
        for grant in [fixed(), all()] {
            for (url, expected) in [
                (ISSUE, "Sentry #17"),
                (u64_max, "Sentry #18446744073709551615"),
                (
                    "https://acme.sentry.io/issues/?project=42&environment=prod",
                    "Sentry issues",
                ),
                ("https://acme.sentry.io/issues/?project=42", "Sentry issues"),
                (
                    "https://acme.sentry.io/releases/?project=42",
                    "Sentry releases",
                ),
            ] {
                assert_eq!(label(url, &grant).as_deref(), Some(expected), "{url}");
            }
        }
        // A grant for all projects labels any well-formed scope.
        assert_eq!(
            label(
                "https://other-org.sentry.io/issues/9/?project=7&environment=eu.staging_2",
                &all()
            )
            .as_deref(),
            Some("Sentry #9")
        );
    }

    #[test]
    fn links_outside_the_grant_have_no_label() {
        for bad in [
            ISSUE.replace("acme", "other"),
            ISSUE.replace("project=42", "project=43"),
            ISSUE.replace("prod", "staging"),
            "https://other.sentry.io/issues/?project=42".into(),
            "https://acme.sentry.io/releases/?project=43".into(),
        ] {
            assert_eq!(label(&bad, &fixed()), None, "{bad}");
            assert!(label(&bad, &all()).is_some(), "{bad}");
        }
    }

    #[test]
    fn malformed_links_have_no_label_for_any_grant() {
        let long = "a".repeat(65);
        for bad in [
            // Not a reviewed shape.
            "https://acme.sentry.io/issues/17/?project=42".to_owned(),
            "https://acme.sentry.io/releases/?project=42&environment=prod".into(),
            "https://acme.sentry.io/releases/17/?project=42".into(),
            "https://acme.sentry.io/issues/17?project=42&environment=prod".into(),
            "https://acme.sentry.io/issues/17/".into(),
            "https://acme.sentry.io/settings/?project=42".into(),
            format!("{ISSUE}&query=x"),
            format!("{ISSUE}#fragment"),
            format!("{ISSUE}/"),
            ISSUE.replace(
                "?project=42&environment=prod",
                "?environment=prod&project=42",
            ),
            // Another host, scheme, port or user.
            ISSUE.replace("acme.sentry.io", "sentry.io"),
            ISSUE.replace("acme.sentry.io", "acme.sentry.io.example.org"),
            ISSUE.replace("acme.sentry.io", "acme.example.sentry.io"),
            ISSUE.replace("acme.sentry.io", "acme.notsentry.io"),
            ISSUE.replace("acme.sentry.io", "acme.sentry.io:8443"),
            ISSUE.replace("https://", "https://user@"),
            ISSUE.replace("https://", "http://"),
            ISSUE.replace("acme", "ACME"),
            ISSUE.replace("acme", &long),
            // Numbers must be canonical, positive and fit in 64 bits.
            ISSUE.replace("/17/", "/017/"),
            ISSUE.replace("/17/", "/0/"),
            ISSUE.replace("/17/", "/18446744073709551616/"),
            ISSUE.replace("/17/", "/-17/"),
            ISSUE.replace("/17/", "/1e3/"),
            ISSUE.replace("project=42", "project=042"),
            ISSUE.replace("project=42", "project=0"),
            ISSUE.replace("project=42", "project=*"),
            // Environment names.
            ISSUE.replace("prod", "None"),
            ISSUE.replace("prod", "."),
            ISSUE.replace("prod", ".."),
            ISSUE.replace("prod", ""),
            ISSUE.replace("prod", &long),
            ISSUE.replace("prod", "pr%6Fd"),
            ISSUE.replace("prod", "prod%20"),
            ISSUE.replace("prod", "a/b"),
            // Slack control characters and non-canonical text.
            format!("{ISSUE}|fake>"),
            format!("{ISSUE}>"),
            format!("<{ISSUE}"),
            format!("{ISSUE} "),
            format!(" {ISSUE}"),
            ISSUE.replace("issues", "Issues"),
            String::new(),
        ] {
            for grant in [fixed(), all()] {
                assert_eq!(label(&bad, &grant), None, "{bad:?}");
            }
        }
    }

    #[test]
    fn only_a_live_scoped_read_grant_for_the_same_plugin_labels_a_link() {
        assert_eq!(citation(ISSUE, &[]), None);
        let mut cases = Vec::new();
        for change in 0..7 {
            let mut g = fixed();
            match change {
                0 => g.approved = false,
                1 => g.plugin = "github".into(),
                2 => g.connection = "personal".into(),
                3 => g.operation = crate::Access::Write,
                4 => g.capabilities = vec!["sentry".into()],
                // The capability and the resource must agree on the mode.
                5 => g.capabilities = vec!["sentry".into(), "sentry_all".into()],
                _ => g.resource["extra"] = json!("x"),
            }
            cases.push(g);
        }
        let mut mixed = all();
        mixed.resource["org"] = json!("acme");
        cases.push(mixed);
        let mut number = fixed();
        number.resource["project_id"] = json!(42);
        cases.push(number);
        for g in &cases {
            assert_eq!(label(ISSUE, g), None, "{g:?}");
        }
        // Other grants on the job neither help nor hide the right one.
        cases.push(fixed());
        assert_eq!(
            label_from_grants(ISSUE, &cases).as_deref(),
            Some("Sentry #17")
        );
    }

    #[test]
    fn every_reviewed_shape_stays_under_its_domain_with_a_safe_label() {
        let mut seen = 0;
        for scope in std::iter::once(scope()).chain(
            super::super::approvals()
                .plugins
                .values()
                .filter_map(|approval| approval.scoped.as_ref()),
        ) {
            for (link, label) in &scope.citations.links {
                seen += 1;
                // The host is one value followed by the reviewed domain.
                let [Part::Text(scheme), Part::Value(host), Part::Text(rest), ..] = &link[..]
                else {
                    panic!("unexpected link shape")
                };
                assert_eq!(scheme, "https://");
                assert!(matches!(scope.citations.values[host].kind, Kind::Label));
                assert!(rest.starts_with(&format!(".{}/", scope.domain)));
                let longest: usize = label
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => text.len(),
                        Part::Value(_) => 64,
                    })
                    .sum();
                assert!(longest <= MAX_LABEL);
            }
        }
        assert!(seen > 0);
    }

    #[test]
    fn malformed_reviewed_shapes_do_not_load() {
        let load = |links: serde_json::Value| {
            serde_json::from_value::<Citations>(json!({
                "values": {"host":{"kind":"label"},"id":{"kind":"number"},"name":{"kind":"name"}},
                "links": links,
            }))
            .is_ok()
        };
        let ok = "https://{host}.example.org/items/{id}/?name={name}";
        assert!(load(json!([{"link":ok,"label":"Item #{id}"}])));
        for (link, label) in [
            ("http://{host}.example.org/{id}", "Item"),
            ("{host}.example.org/{id}", "Item"),
            ("https://{host}.example.org/{other}", "Item"),
            ("https://{host}.example.org/{id}{name}", "Item"),
            ("https://{host}-{id}.example.org/", "Item"),
            ("https://{host}.example.org/{name}.json", "Item"),
            ("https://{host}.example.org/{id}/{id}", "Item"),
            ("https://{host}.example.org/{id", "Item"),
            ("https://{host}.example.org/id}", "Item"),
            ("https://{host}.example.org/{ID}", "Item"),
            ("https://{host}.example.org/a|b", "Item"),
            ("https://{host}.example.org/a b", "Item"),
            (ok, "Item {missing}"),
            (ok, "Item <{id}>"),
            (ok, "Item|{id}"),
            (ok, "Item &amp; {id}"),
        ] {
            assert!(
                !load(json!([{"link":link,"label":label}])),
                "{link} {label}"
            );
        }
        let many = vec![json!({"link":ok,"label":"Item"}); MAX_LINKS + 1];
        assert!(!load(json!(many)));
        assert!(
            serde_json::from_value::<Citations>(json!({"values":{},"links":[],"extra":1})).is_err()
        );
    }
}
