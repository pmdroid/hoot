use super::extract::{Batch, Kind};
use crate::notes::{Source, Version};

struct Claim {
    kind: &'static str,
    subject: String,
    value: String,
}

pub(super) struct Fact {
    candidate: Claim,
    correction: bool,
}

fn slug(s: &str) -> bool {
    (2..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.ends_with('-')
        && !s.contains("--")
        && ![
            "secret",
            "password",
            "token",
            "private",
            "xox",
            "xapp-",
            "sk-",
            "akia",
            "bearer",
            "oauth",
            "ghp",
            "api-key",
            "credential",
            "ignore",
            "execute",
            "sudo",
            "maybe",
            "probably",
            "personal",
            "confidential",
            "passwd",
            "apikey",
            "access-key",
        ]
        .iter()
        .any(|word| s.contains(word))
}

fn repository(s: &str) -> bool {
    s.split_once('/')
        .is_some_and(|(owner, name)| slug(owner) && slug(name))
}

impl Fact {
    // Until PAS-3998 validates broader evidence and merges, only the
    // original whole-turn grammar can authorize a write.
    pub(super) fn validate(text: &str, batch: Batch) -> Option<Self> {
        let [candidate] = batch.candidates.as_slice() else {
            return None;
        };
        let fact = Self::parse(text)?;
        let kind = match candidate.kind {
            Kind::Repository => "repository",
            Kind::Ownership => "ownership",
            Kind::Decision => "decision",
            Kind::Fix => "fix",
            Kind::Troubleshooting => "troubleshooting",
            Kind::Architecture | Kind::Convention => return None,
        };
        (candidate.evidence == text
            && kind == fact.candidate.kind
            && candidate.subject == fact.candidate.subject
            && candidate.value == fact.candidate.value
            && candidate.correction == fact.correction)
            .then_some(fact)
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        if text.len() > 384 || !text.is_ascii() || text.chars().any(char::is_control) {
            return None;
        }
        let lower = text.trim().to_ascii_lowercase();
        let sentence = lower.strip_suffix('.').unwrap_or(&lower);
        let sentence = [
            "correction: ",
            "actually, ",
            "actually ",
            "quick correction: ",
        ]
        .iter()
        .find_map(|p| sentence.strip_prefix(p))
        .unwrap_or(sentence);
        let sentence = sentence.strip_prefix("the ").unwrap_or(sentence);
        let words = sentence.split_ascii_whitespace().collect::<Vec<_>>();
        let (kind, subject, value, correction) = match words.as_slice() {
            [s, "moved", "from", old, "to", v]
            | [s, "repo" | "repository", "moved", "from", old, "to", v]
                if repository(old) =>
            {
                ("repository", s, v, true)
            }
            [s, "moved", "to", v]
            | [s, "service", "moved", "to", v]
            | [s, "repo" | "repository", "has", "moved", "to", v]
            | ["repo" | "repository", "for", s, "moved", "to", v]
            | [s, "has", "moved", "to", v]
            | [s, "repo" | "repository", "moved", "to", v]
            | [s, "is", "now", "in" | "at", v]
            | [s, "now", "lives", "in" | "at", v]
            | [s, "repo" | "repository", "is", "now", v] => ("repository", s, v, true),
            [s, "is", "in" | "at", v]
            | [s, "lives", "in" | "at", v]
            | [s, "repo" | "repository", "is", v]
            | ["repo" | "repository", "for", s, "is", v] => ("repository", s, v, false),
            [s, "is", "owned", "by", v, "team"]
            | [s, "is", "owned", "by", "the", v, "team"]
            | [v, "team", "owns", s] => ("ownership", s, v, false),
            ["we", "chose", v, "for", s] | [s, "service", "uses", v] => ("decision", s, v, false),
            [v, "fixed", s] | [s, "was", "fixed", "by", v] => ("fix", s, v, false),
            [s, "is", "caused", "by", v] | [s, "indicate" | "indicates", v] => {
                ("troubleshooting", s, v, false)
            }
            _ => return None,
        };
        if !slug(subject)
            || !(if kind == "repository" {
                repository(value)
            } else {
                slug(value)
            })
        {
            return None;
        }
        Some(Self {
            candidate: Claim {
                kind,
                subject: subject.to_string(),
                value: value.to_string(),
            },
            correction,
        })
    }

    pub(super) fn path(&self) -> String {
        let c = &self.candidate;
        let topic = if c.kind == "repository" {
            "services"
        } else {
            c.kind
        };
        format!("{topic}/{}.md", c.subject)
    }
    pub(super) fn title(&self) -> String {
        format!("{} {}", self.candidate.subject, self.candidate.kind)
    }

    pub(super) fn merge(&self, source: &Source, old: Option<&Version>) -> Option<String> {
        let c = &self.candidate;
        // Only an exact administrator-approved mapping can verify a claim.
        // A repository owner grant or a model's confidence is insufficient.
        let verified = c.kind == "repository"
            && source
                .grants
                .iter()
                .any(|g| g.resource["service"] == c.subject && g.resource["repository"] == c.value);
        let label = if verified {
            "Verified"
        } else if self.correction {
            "Reported move"
        } else {
            "Reported"
        };
        let line = format!("{label}: {}", c.value);
        let Some(old) = old else { return Some(line) };
        let primary = old.markdown.lines().next()?;
        let (strength, value) = primary.split_once(": ")?;
        if !matches!(strength, "Verified" | "Reported move" | "Reported") {
            return None;
        }
        let latest = old.sources.iter().map(|s| s.verified_at).max()?;
        if source.verified_at <= latest {
            return None;
        }
        if verified && (value != c.value || strength != "Verified" || old.markdown != line) {
            return Some(line);
        }
        if value == c.value || strength == "Verified" {
            return None;
        }
        if self.correction {
            return Some(line);
        }
        let conflict = format!("{primary}\nConflicting report: {}", c.value);
        (conflict != old.markdown).then_some(conflict)
    }
}
