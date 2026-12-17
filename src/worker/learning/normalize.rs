use super::*;
use crate::{Job, notes::valid_path};

fn prose(text: &str) -> bool {
    !text.to_lowercase().contains("verbatim")
        && !text.to_lowercase().contains("exactly")
        && text
            .chars()
            .all(|c| c.is_alphabetic() || " ,’'!?-:".contains(c))
}

fn stripped(text: &str) -> &str {
    for filler in [
        "also ",
        "also, ",
        "by the way, ",
        "by the way ",
        "actually, ",
        "correction: ",
    ] {
        if text.to_ascii_lowercase().starts_with(filler) {
            return text[filler.len()..].trim_start();
        }
    }
    text
}

fn pet(text: &str) -> Option<(&str, &str)> {
    let words = text.split_whitespace().collect::<Vec<_>>();
    let (kind, name) = match words.as_slice() {
        [name, "is", "my", kind] => (*kind, *name),
        ["My" | "my", kind, "is", "named", name] => (*kind, *name),
        _ => return None,
    };
    (matches!(kind, "dog" | "cat" | "pet" | "rabbit" | "bird" | "hamster")
        && name.chars().all(char::is_alphabetic)
        && !["this", "that", "it", "he", "she", "not", "who", "which"]
            .contains(&name.to_lowercase().as_str()))
    .then_some((kind, name))
}

pub(crate) fn attributed(text: &str, speaker: &str) -> Option<String> {
    let text = stripped(text);
    if let Some((kind, name)) = pet(text) {
        let mut chars = name.chars();
        let initial = chars.next()?.to_ascii_uppercase();
        return Some(format!(
            "{speaker}’s {kind} is named {initial}{}.",
            chars.as_str()
        ));
    }
    for (prefix, verb) in [
        ("i use ", "uses"),
        ("i prefer ", "prefers"),
        ("i like ", "likes"),
        ("i am ", "is"),
        ("i have ", "has"),
        ("i work ", "works"),
        ("i live ", "lives"),
        ("i don't ", "doesn’t"),
        ("i do not ", "does not"),
        ("my ", "’s"),
    ] {
        if text.to_ascii_lowercase().starts_with(prefix) {
            let tail = &text[prefix.len()..];
            if tail.split_whitespace().any(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "i" | "my" | "me" | "mine" | "and" | "or"
                )
            }) {
                return None;
            }
            let space = if prefix == "my " { "" } else { " " };
            return Some(format!("{speaker}{space}{verb} {tail}"));
        }
    }
    None
}

pub(super) fn topic(text: &str) -> String {
    let text = stripped(text);
    let lower = text.to_ascii_lowercase();
    if lower
        .split_whitespace()
        .any(|w| matches!(w, "dog" | "cat" | "pet" | "rabbit" | "bird" | "hamster"))
    {
        return "pets".into();
    }
    let subject = lower
        .rsplit_once(" for ")
        .map_or(lower.as_str(), |(_, purpose)| purpose);
    let word = subject
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| {
            w.len() > 2
                && w.as_bytes()[0].is_ascii_lowercase()
                && !"the our use prefer like that this and are https http"
                    .split_whitespace()
                    .any(|skip| skip == *w)
        });
    match word {
        Some(w) if w.len() <= 30 && valid_path(&format!("channel/{w}.md")) => w.into(),
        _ => "notes".into(),
    }
}

pub(super) async fn channel(
    app: &App,
    j: &Job,
    text: &str,
    topic: &str,
    label: &str,
) -> Option<String> {
    if !prose(text) {
        return None;
    }
    let key = settings::run_secret(app, "openrouter", j.scope_revision)
        .await
        .ok()?;
    let providers = app.providers.clone();
    let prompt = serde_json::json!({"fact":text,"topics":[topic]}).to_string();
    let remaining = (j.deadline - Utc::now())
        .to_std()
        .ok()?
        .checked_sub(Duration::from_secs(1))?;
    let proposal = timeout(
        remaining.min(Duration::from_secs(6)),
        extract::explicit(&prompt, move |body| async move {
            providers.chat(&key, &body).await.ok()
        }),
    )
    .await
    .ok()?
    .ok()?;
    if proposal.topic != topic
        || proposal.fact != stripped(text)
        || !privacy::safe_note(&proposal.fact)
    {
        return None;
    }
    let fact = attributed(&proposal.fact, label).unwrap_or_else(|| {
        if proposal.fact.split_whitespace().any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "i" | "my" | "me" | "mine" | "i'm" | "i’m"
            )
        }) {
            format!("{label} said “{}”", proposal.fact)
        } else {
            proposal.fact
        }
    });
    content::validate_note(&fact, 300).ok()?;
    Some(fact)
}

pub(super) fn personal(text: &str) -> Option<String> {
    prose(text)
        .then(|| attributed(text, "The requester"))
        .flatten()
        .filter(|s| content::validate_note(s, 300).is_ok())
}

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

fn slot(fact: &str) -> Option<String> {
    let lower = fact.to_lowercase();
    if let Some((_, tail)) = lower.split_once("’s ")
        && let Some((kind, _)) = tail.split_once(" is named ")
    {
        return Some(format!("pet {kind}"));
    }
    for verb in [" uses ", " use ", " prefers ", " prefer ", " is "] {
        if let Some((subject, value)) = lower.split_once(verb) {
            if let Some((_, purpose)) = value.rsplit_once(" for ") {
                return Some(format!("{subject}{verb}for {purpose}"));
            }
            if !subject.contains(' ')
                && !matches!(
                    subject,
                    "i" | "we" | "that" | "this" | "it" | "they" | "you"
                )
                && !value.contains(' ')
            {
                return Some(format!("{subject}{verb}"));
            }
        }
    }
    None
}

pub(crate) fn merge(old: Option<&File>, fact: &str, request: &str) -> String {
    let Some(old) = old else { return fact.into() };
    let body = &old.current.markdown;
    if body == fact || body.lines().any(|line| line == fact) {
        return body.clone();
    }
    let request = request.to_ascii_lowercase();
    if !body.contains("```")
        && !fact.contains(['\n', '`'])
        && let Some(key) = slot(fact)
        && (!key.starts_with("pet ")
            || request.contains("actually")
            || request.contains("correction")
            || request.contains(" is named "))
    {
        let mut lines = body.lines().collect::<Vec<_>>();
        let mut matches = lines
            .iter_mut()
            .filter(|line| slot(line).as_ref() == Some(&key));
        if let Some(line) = matches.next()
            && matches.next().is_none()
        {
            *line = fact;
            return lines.join("\n");
        }
    }
    format!("{body}\n{fact}")
}
