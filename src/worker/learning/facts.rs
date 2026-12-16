use super::{
    extract::{Batch, Candidate, Kind},
    privacy,
};
use crate::notes::{Source, Version};

#[derive(PartialEq)]
struct Claim {
    kind: &'static str,
    subject: String,
    value: String,
}

#[derive(PartialEq)]
pub(super) struct Fact {
    previous: Option<String>,
    candidate: Claim,
    correction: bool,
    pub(super) investigation: bool,
}

fn slug(s: &str) -> bool {
    (2..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !matches!(
            s,
            "a" | "an"
                | "and"
                | "the"
                | "we"
                | "is"
                | "was"
                | "now"
                | "team"
                | "squad"
                | "service"
                | "repo"
                | "repository"
                | "none"
                | "null"
                | "tbd"
                | "true"
                | "all"
                | "some"
        )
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
    pub(super) fn validate(text: &str, batch: Batch) -> Vec<Self> {
        if batch.candidates.len() > 2 || !privacy::eligible(text) {
            return Vec::new();
        }
        // Parse the original independently, including statements Rig omitted.
        // Splitting str on delimiters preserves UTF-8 boundaries.
        let mut clauses = Vec::new();
        for sentence in text.split(['.', '。']) {
            let parts: Vec<_> = sentence
                .split(" and ")
                .map(|s| s.trim().trim_end_matches(','))
                .map(|s| (s, Self::parse(s)))
                .collect();
            // "Platform and Data team owns X" and "owns X and Y" are
            // ambiguous. Both sides must independently state a relation.
            if parts.len() > 1 && parts.iter().any(|(_, fact)| fact.is_none()) {
                return Vec::new();
            }
            clauses.extend(parts);
        }
        let mut facts = Vec::new();
        for candidate in batch.candidates {
            if !candidate.in_bounds(text) {
                continue;
            }
            let evidence = candidate.evidence.trim().trim_end_matches(['.', '。']);
            let Some(fact) = Self::parse(evidence) else {
                continue;
            };
            let c = &fact.candidate;
            if !fact.accepts(&candidate)
                || !clauses
                    .iter()
                    .any(|(s, parsed)| s.contains(evidence) && parsed.as_ref() == Some(&fact))
                || clauses.iter().any(|(s, parsed)| match parsed {
                    Some(other) => {
                        other.candidate.kind == c.kind
                            && other.candidate.subject == c.subject
                            && other.candidate.value != c.value
                    }
                    None => s
                        .split([' ', ','])
                        .any(|word| word.eq_ignore_ascii_case(&c.subject)),
                })
                || facts.iter().any(|other: &Self| other.candidate == *c)
            {
                continue;
            }
            facts.push(fact);
        }
        facts
    }

    fn accepts(&self, candidate: &Candidate) -> bool {
        let kind = match candidate.kind {
            Kind::Repository => "repository",
            Kind::Ownership => "ownership",
            Kind::Decision => "decision",
            Kind::Fix => "fix",
            Kind::Troubleshooting => "troubleshooting",
            Kind::Architecture => "architecture",
            Kind::Convention => "convention",
        };
        let c = &self.candidate;
        kind == c.kind
            && candidate.subject.trim().eq_ignore_ascii_case(&c.subject)
            && candidate.value.trim().eq_ignore_ascii_case(&c.value)
            && candidate.correction == self.correction
    }

    fn parse(text: &str) -> Option<Self> {
        let lower = text.trim().to_lowercase();
        let sentence = ["by the way, ", "fyi, ", "as of today, ", "for context, "]
            .iter()
            .find_map(|prefix| lower.strip_prefix(prefix))
            .unwrap_or(&lower);
        let corrected = [
            "correction: ",
            "actually, ",
            "actually ",
            "quick correction: ",
        ]
        .iter()
        .find_map(|p| sentence.strip_prefix(p));
        let sentence = corrected.unwrap_or(sentence);
        let sentence = sentence.strip_prefix("the ").unwrap_or(sentence);
        let words = sentence.split_ascii_whitespace().collect::<Vec<_>>();
        let mut previous = None;
        let (kind, subject, value, correction) = match words.as_slice() {
            [s, "moved", "from", old, "to", v]
            | [s, "repo" | "repository", "moved", "from", old, "to", v]
                if repository(old) && old != v =>
            {
                previous = Some(old.to_string());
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
            [s, "is", "owned" | "maintained", "by", v, "team" | "squad"]
            | [
                s,
                "is",
                "owned" | "maintained",
                "by",
                "the",
                v,
                "team" | "squad",
            ]
            | [v, "team" | "squad", "owns" | "maintains" | "manages", s]
            | [
                v,
                "team" | "squad",
                "owns" | "maintains",
                "the",
                s,
                "service",
            ]
            | [v, "team" | "squad", "is", "responsible", "for", s]
            | [s, "belongs", "to", "the", v, "team" | "squad"]
            | [s, "is", "maintained", "by", "team", v]
            | ["team" | "équipe", v, "owns" | "maintains", s] => ("ownership", s, v, false),
            [v, "team" | "squad", "now", "owns" | "maintains", s]
            | [s, "is", "now", "owned", "by", "the", v, "team" | "squad"]
            | [s, "is", "now", "owned", "by", v, "team" | "squad"] => ("ownership", s, v, false),
            ["ownership", "of", s, "moved", "to", "the", v, "team"]
            | [v, "team", "took", "over", "ownership", "of", s] => ("ownership", s, v, true),
            ["we", "chose" | "adopted", v, "for", s]
            | ["we", "decided", "to", "use", v, "for", s]
            | [s, "service", "uses", v] => ("decision", s, v, false),
            [s, "runs", "on", v] | [s, "depends", "on", v] | [s, "routes", "traffic", "to", v] => {
                ("architecture", s, v, false)
            }
            ["we", "standardized", "on", v, "for", s] | [s, "naming", "convention", "is", v] => {
                ("convention", s, v, false)
            }
            [v, "fixed" | "resolved", s] | [s, "was", "fixed" | "resolved", "by", v] => {
                ("fix", s, v, false)
            }
            [s, "is", "caused", "by", v] | [s, "indicate" | "indicates", v] => {
                ("troubleshooting", s, v, false)
            }
            _ => return Self::finding(&words, corrected.is_some()),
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
            previous,
            investigation: false,
            correction: correction || corrected.is_some(),
        })
    }

    fn finding(words: &[&str], correction: bool) -> Option<Self> {
        fn phrase(words: &[&str]) -> Option<String> {
            let words = words.strip_prefix(&["the"]).unwrap_or(words);
            if !(1..=4).contains(&words.len())
                || !words.iter().all(|w| {
                    slug(w)
                        && !matches!(
                            *w,
                            "by" | "were"
                                | "are"
                                | "caused"
                                | "fixed"
                                | "resolved"
                                | "suspected"
                                | "unconfirmed"
                                | "possible"
                                | "potential"
                                | "seems"
                                | "appears"
                                | "seem"
                                | "suggest"
                                | "suggested"
                                | "propose"
                                | "proposed"
                                | "recommend"
                                | "recommended"
                                | "plan"
                                | "planned"
                                | "possible-cause"
                        )
                })
            {
                return None;
            }
            let id = words.join("-");
            slug(&id).then_some(id)
        }
        let i = words
            .iter()
            .position(|w| matches!(*w, "fixed" | "resolved" | "caused"))?;
        let kind = if words[i] == "caused" {
            "troubleshooting"
        } else {
            "fix"
        };
        let (left, right) = (&words[..i], &words[i + 1..]);
        let (subject, value) = match (left, right) {
            ([s @ .., "was" | "were" | "is" | "are"], ["by", v @ ..]) => (s, v),
            _ => (right, left),
        };
        Some(Self {
            previous: None,
            investigation: false,
            correction,
            candidate: Claim {
                kind,
                subject: phrase(subject)?,
                value: phrase(value)?,
            },
        })
    }

    pub(super) fn is_finding(line: &str) -> bool {
        line.split(['.', '。'])
            .any(|s| Self::parse(s).is_some_and(|f| f.conclusion()))
    }
    pub(super) fn contradicted_by(&self, line: &str) -> bool {
        line.split(['.', '。'])
            .flat_map(|s| s.split(" and "))
            .filter_map(Self::parse)
            .any(|f| f.path() == self.path() && f.candidate != self.candidate)
    }

    pub(super) fn conclusion(&self) -> bool {
        !self.correction && matches!(self.candidate.kind, "fix" | "troubleshooting")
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
        let label = if self.investigation {
            "Investigation"
        } else if verified {
            "Verified"
        } else if self.correction && c.kind == "repository" {
            "Reported move"
        } else {
            "Reported"
        };
        let line = format!("{label}: {}", c.value);
        let Some(old) = old else { return Some(line) };
        let primary = old.markdown.lines().next()?;
        let (strength, value) = primary.split_once(": ")?;
        if !matches!(
            strength,
            "Verified" | "Reported move" | "Reported" | "Investigation"
        ) {
            return None;
        }
        if old.sources.iter().any(|s| s.run == source.run) {
            return None;
        }
        if verified && strength != "Verified" {
            return Some(line);
        }
        let latest = old.sources.iter().filter_map(|s| s.event_micros).max();
        let newer = match (source.event_micros, latest) {
            (Some(event), Some(last)) => event > last,
            _ => source.verified_at > old.sources.iter().map(|s| s.verified_at).max()?,
        };
        if !newer || (strength == "Verified" && !verified) {
            return None;
        }
        let targets_primary = self.previous.as_deref().is_none_or(|from| from == value);
        if verified || (self.correction && targets_primary) {
            // A restatement alone must not create a revision. A correction
            // confirming the primary can, however, settle a dispute.
            return (value != c.value || primary != old.markdown).then_some(line);
        }
        let conflict = format!("Conflicting report: {}", c.value);
        if value == c.value
            || old.markdown.lines().any(|l| l == conflict)
            || old.markdown.lines().count() >= 32
        {
            return None;
        }
        Some(format!("{}\n{conflict}", old.markdown))
    }
}
