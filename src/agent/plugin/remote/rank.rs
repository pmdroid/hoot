//! A small, local BM25 index over registered MCP tool metadata.
use std::collections::{BTreeSet, HashMap};

const K1: f64 = 1.2;
const B: f64 = 0.75;
const NAME_WEIGHT: u32 = 3;

pub(super) fn tokens(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut token = String::new();
    let mut previous: Option<char> = None;
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if !c.is_alphanumeric() {
            if !token.is_empty() {
                found.push(std::mem::take(&mut token));
            }
            previous = None;
            continue;
        }
        if c.is_uppercase()
            && previous.is_some_and(|previous| {
                previous.is_lowercase()
                    || (previous.is_uppercase()
                        && chars.peek().is_some_and(|next| next.is_lowercase()))
            })
            && !token.is_empty()
        {
            found.push(std::mem::take(&mut token));
        }
        token.extend(c.to_lowercase());
        previous = Some(c);
    }
    if !token.is_empty() {
        found.push(token);
    }
    found
}

pub(in crate::agent::plugin) struct Document {
    name: Vec<String>,
    counts: HashMap<String, u32>,
    len: u32,
}
impl Document {
    pub(in crate::agent::plugin) fn new(plugin: &str, name: &str, description: &str) -> Self {
        let name = tokens(name);
        let mut counts = HashMap::new();
        for term in tokens(plugin).into_iter().chain(name.iter().cloned()) {
            *counts.entry(term).or_insert(0) += NAME_WEIGHT;
        }
        for term in tokens(description) {
            *counts.entry(term).or_insert(0) += 1;
        }
        let len = counts.values().sum();
        Self { name, counts, len }
    }

    fn exact_name(&self, terms: &[String]) -> f64 {
        if self.name.is_empty() {
            return 0.0;
        }
        let compact = self.name.concat();
        if terms
            .windows(self.name.len())
            .any(|words| words == self.name)
            || terms.contains(&compact)
        {
            100.0 * self.name.len() as f64
        } else {
            0.0
        }
    }
}

/// Score only the offered catalog. Weight names in the document, then use
/// BM25 inverse document frequency, frequency saturation and length normalization.
pub(super) fn rank<'a>(
    terms: &[String],
    docs: impl Iterator<Item = (&'a str, &'a Document)>,
    limit: usize,
) -> Vec<(&'a str, f64)> {
    let docs: Vec<_> = docs.collect();
    if docs.is_empty() || limit == 0 {
        return vec![];
    }
    let size = docs.len() as f64;
    let avg = (docs.iter().map(|(_, d)| f64::from(d.len)).sum::<f64>() / size).max(1.0);
    let terms = &terms[..terms.len().min(64)];
    let unique: BTreeSet<_> = terms.iter().collect();
    let stats: Vec<_> = unique
        .into_iter()
        .filter_map(|term| {
            let freq = docs
                .iter()
                .filter(|(_, d)| d.counts.contains_key(term))
                .count() as f64;
            (freq > 0.0).then(|| (term, (1.0 + (size - freq + 0.5) / (freq + 0.5)).ln()))
        })
        .collect();
    let mut hits: Vec<_> = docs
        .into_iter()
        .filter_map(|(id, doc)| {
            let scale = K1 * (1.0 - B + B * f64::from(doc.len) / avg);
            let score: f64 = stats
                .iter()
                .filter_map(|(term, idf)| {
                    let count = f64::from(*doc.counts.get(*term)?);
                    Some(idf * count * (K1 + 1.0) / (count + scale))
                })
                .sum();
            let score = score + doc.exact_name(terms);
            (score > 0.0).then_some((id, score))
        })
        .collect();
    hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_tools_and_user_terms() {
        assert_eq!(
            tokens("Gmail.SendEmail HTTPStatus äÖ"),
            ["gmail", "send", "email", "http", "status", "ä", "ö"]
        );
    }

    #[test]
    fn rare_matching_tool_beats_repeated_common_words() {
        let docs = [
            (
                "specific",
                Document::new("mail", "sendEmail", "Send a message"),
            ),
            (
                "listed",
                Document::new("mail", "listEmail", &"email ".repeat(24)),
            ),
            (
                "searched",
                Document::new("mail", "searchEmail", "Find email"),
            ),
            (
                "unrelated",
                Document::new("issues", "openIssue", "Open an issue"),
            ),
        ];
        let results = rank(
            &tokens("send email"),
            docs.iter().map(|(id, d)| (*id, d)),
            2,
        );
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "specific");
        assert!(results[0].1 > results[1].1);
    }

    #[test]
    fn exact_issue_creation_beats_related_operations() {
        let docs = [
            (
                "label",
                Document::new("Linear", "CreateIssueLabel", "Create an issue label"),
            ),
            (
                "view",
                Document::new("Linear", "CreateIssueView", "Create a view"),
            ),
            (
                "issue",
                Document::new(
                    "Linear",
                    "CreateIssue",
                    &"Details about linking a parent and choosing a team. ".repeat(16),
                ),
            ),
        ];
        for query in ["linear create issue", "linear createissue", "CreateIssue"] {
            let hits = rank(
                &tokens(query),
                docs.iter().map(|(id, document)| (*id, document)),
                2,
            );
            assert_eq!(hits.first().unwrap().0, "issue");
        }
    }

    #[test]
    fn deterministic_ties_and_bounded_results() {
        let doc = Document::new("monitor", "list", "List monitors");
        assert_eq!(
            rank(
                &tokens("monitor"),
                [("z", &doc), ("a", &doc)].into_iter(),
                1
            )[0]
            .0,
            "a"
        );
        assert!(rank(&tokens("jira"), [("z", &doc)].into_iter(), 8).is_empty());
    }
}
