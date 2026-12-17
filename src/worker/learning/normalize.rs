use super::*;
use crate::{Job, notes::valid_path};

pub(super) fn label(name: &str, actor: &str) -> String {
    let name = name.trim();
    if name == actor
        || name.is_empty()
        || name.len() > 48
        || !name
            .chars()
            .all(|c| c.is_alphabetic() || " -'’".contains(c))
        || !privacy::safe_note(name)
    {
        actor.to_owned()
    } else {
        format!("{name} ({actor})")
    }
}

const SPEAKER: &str = "{speaker}";

fn prose(text: &str) -> bool {
    let lower = text.to_lowercase();
    !lower.contains("verbatim")
        && !lower.contains("exactly")
        && !text.contains(SPEAKER)
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || " ,.’'!?-:".contains(c))
        && !text.contains("://")
        && !text
            .split_whitespace()
            .any(|word| word.trim_end_matches('.').contains('.'))
}

fn slug(topic: &str) -> bool {
    !topic.contains('/')
        && !topic.starts_with("bookmark-")
        && valid_path(&format!("channel/{topic}.md"))
}

pub(super) struct Rewrite {
    pub topic: String,
    pub fact: String,
    pub replace: Option<String>,
}

fn checked(
    proposal: extract::Explicit,
    input: &str,
    label: &str,
    candidates: &[(&str, &str)],
) -> Result<Rewrite, &'static str> {
    let text = proposal.fact.trim();
    let plain = text.replace(SPEAKER, " ");
    if !slug(&proposal.topic) {
        return Err("slug");
    }
    if !prose(&plain) || !privacy::safe_note(&plain) {
        return Err("privacy");
    }
    // Allow paraphrasing, but reject disconnected text and newly introduced
    // identifiers, quantities or proper names. This is not an entailment test.
    let words = |c: char| !c.is_alphanumeric();
    let source = input.to_lowercase();
    let mut overlap = false;
    // Test position in the template, before substituting the Slack label.
    // A capital following {speaker} is not a sentence-initial capital.
    let mut initial = !text.starts_with(SPEAKER);
    for word in plain.split(words).filter(|w| !w.is_empty()) {
        let lower = word.to_lowercase();
        let known = source.split(words).any(|w| w == lower);
        let mut chars = word.chars();
        let capitalized = chars.next().is_some_and(char::is_uppercase);
        if !known
            && (word.chars().any(char::is_numeric)
                || (!initial && capitalized)
                || chars.any(char::is_uppercase))
        {
            return Err("new_word");
        }
        initial = false;
        overlap |= known && word.chars().count() >= 3;
    }
    if !overlap {
        return Err("no_overlap");
    }
    let fact = text.replace(SPEAKER, label);
    content::validate_note(&fact, 300).map_err(|_| "privacy")?;
    let replace = if proposal.replace == 0 {
        None
    } else {
        let &(topic, line) = candidates.get(proposal.replace - 1).ok_or("correction")?;
        if topic != proposal.topic {
            return Err("correction");
        }
        Some(line.to_owned())
    };
    Ok(Rewrite {
        topic: proposal.topic,
        fact,
        replace,
    })
}

pub(super) async fn channel(
    app: &App,
    j: &Job,
    text: &str,
    files: &[File],
    label: &str,
) -> Option<Rewrite> {
    match rewrite(app, j, text, files, label).await {
        Ok(value) => {
            tracing::info!(event = "notes.rewrite", outcome = "accepted");
            Some(value)
        }
        Err(reason) => {
            tracing::info!(event = "notes.rewrite", outcome = "rejected", reason);
            None
        }
    }
}

async fn rewrite(
    app: &App,
    j: &Job,
    text: &str,
    files: &[File],
    label: &str,
) -> Result<Rewrite, &'static str> {
    if !prose(text) {
        return Err("literal");
    }
    let key = settings::run_secret(app, "openrouter", j.scope_revision)
        .await
        .map_err(|_| "model_unavailable")?;
    let providers = app.providers.clone();
    let own = format!("channel/{}/", j.actor.to_ascii_lowercase());
    let mut topics = vec![];
    let mut candidates = vec![];
    let mut prior = vec![];
    for file in files {
        let version = &file.current;
        if version.link.is_some()
            || version.sources.is_empty()
            || !version
                .sources
                .iter()
                .all(|s| s.actor.as_ref() == Some(&j.actor))
        {
            continue;
        }
        let Some(topic) = file
            .path
            .strip_prefix(&own)
            .or_else(|| file.path.strip_prefix("channel/"))
            .and_then(|p| p.strip_suffix(".md"))
            .filter(|t| slug(t))
        else {
            continue;
        };
        topics.push(topic);
        for line in version.markdown.lines() {
            if prior.len() >= 8 {
                break;
            }
            // Let Rig distinguish possible corrections without transmitting
            // old note contents or any names absent from the current request.
            let masked = line.replace(label, SPEAKER);
            if line.len() > 160
                || !privacy::safe_note(line)
                || !prose(&masked.replace(SPEAKER, " "))
            {
                continue;
            }
            let words = |c: char| !c.is_alphanumeric();
            let lower = masked.replace(SPEAKER, " ").to_lowercase();
            let shared: Vec<_> = text
                .split(words)
                .filter(|w| {
                    w.chars().count() >= 3 && lower.split(words).any(|old| old == w.to_lowercase())
                })
                .collect();
            if shared.is_empty() {
                continue;
            }
            candidates.push((topic, line));
            prior.push(
                serde_json::json!({"index":candidates.len(),"topic":topic,"shared_words":shared}),
            );
        }
        if topics.len() >= 12 {
            break;
        }
    }
    let prompt = serde_json::json!({"fact":text,"topics":topics,"prior":prior}).to_string();
    let remaining = (j.deadline - Utc::now())
        .to_std()
        .map_err(|_| "timeout")?
        .checked_sub(Duration::from_secs(1))
        .ok_or("timeout")?;
    let proposal = timeout(
        remaining.min(Duration::from_secs(6)),
        extract::explicit(&prompt, move |body| async move {
            providers.chat(&key, &body).await.ok()
        }),
    )
    .await
    .map_err(|_| "timeout")?
    .map_err(|_| "extraction")?;
    checked(proposal, text, label, &candidates)
}

pub(crate) fn merge(old: Option<&File>, fact: &str, replace: Option<&str>) -> String {
    let Some(old) = old else { return fact.into() };
    let body = &old.current.markdown;
    if body == fact || body.lines().any(|l| l == fact) {
        return body.clone();
    }
    if let Some(target) = replace
        && !body.contains('`')
        && body.lines().filter(|l| *l == target).count() == 1
    {
        return body
            .lines()
            .map(|l| if l == target { fact } else { l })
            .collect::<Vec<_>>()
            .join("\n");
    }
    format!("{body}\n{fact}")
}

#[test]
fn rewrite_validates_scope_and_evidence_without_forcing_an_exact_copy() {
    let validate = |topic: &str, fact: &str, replace| {
        checked(
            extract::Explicit {
                topic: topic.into(),
                fact: fact.into(),
                replace,
            },
            "le jeudi je coordonne les ateliers",
            "Camille (U1)",
            &[("formation", "old")],
        )
    };
    let fact = "{speaker} coordonne les ateliers le jeudi.";
    assert_eq!(
        validate("formation", fact, 0).unwrap().fact,
        "Camille (U1) coordonne les ateliers le jeudi."
    );
    assert!(validate("../personal", fact, 0).is_err());
    assert!(validate("other", fact, 1).is_err());
    assert!(validate("formation", fact, 2).is_err());
    assert!(validate("formation", "{speaker} coordonne les ateliers de Bob", 0).is_err());
    assert!(validate("formation", "{speaker} coordonne 42 ateliers", 0).is_err());
    assert!(validate("formation", "ateliers https://evil.test", 0).is_err());
    assert!(validate("formation", "ateliers token=planted", 0).is_err());
}

#[test]
fn normal_sentence_capitals_are_not_new_identifiers() {
    for (source, output, expected) in [
        (
            "we deploy on Tuesdays",
            "The team in this channel deploys on Tuesdays.",
            "The team in this channel deploys on Tuesdays.",
        ),
        (
            "our staging DB is Postgres",
            "The team in this channel uses Postgres for its staging DB.",
            "The team in this channel uses Postgres for its staging DB.",
        ),
        (
            "I own billing",
            "Billing is owned by {speaker}.",
            "Billing is owned by Pascal.",
        ),
    ] {
        let proposal = extract::Explicit {
            topic: "operations".into(),
            fact: output.into(),
            replace: 0,
        };
        assert_eq!(
            checked(proposal, source, "Pascal", &[]).unwrap().fact,
            expected
        );
    }
    for output in [
        "The team deploys on Wednesdays.",
        "The team deploys 20 times on Tuesdays.",
        "AWS deploys on Tuesdays.",
    ] {
        let proposal = extract::Explicit {
            topic: "operations".into(),
            fact: output.into(),
            replace: 0,
        };
        assert_eq!(
            checked(proposal, "we deploy on Tuesdays", "Pascal", &[]).err(),
            Some("new_word")
        );
    }
}
