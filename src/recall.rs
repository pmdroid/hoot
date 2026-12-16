use crate::{
    App, Job,
    notes::{Audience, File},
};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeSet};

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(|w| match w.to_lowercase().as_str() {
            "emails" | "mail" => "email".into(),
            _ => w.to_lowercase(),
        })
        .collect()
}

fn environment(word: &str) -> Option<&'static str> {
    match word {
        "prod" | "production" => Some("production"),
        "stage" | "staging" => Some("staging"),
        "dev" | "development" => Some("development"),
        "test" | "testing" => Some("test"),
        _ => None,
    }
}

fn ranked(files: Vec<File>, query: &str, configured: &str) -> Vec<File> {
    let mut terms = words(query);
    let configured = configured.to_lowercase();
    let configured = environment(&configured).unwrap_or(&configured);
    let env = terms
        .iter()
        .find_map(|s| environment(s))
        .unwrap_or(configured);
    terms.retain(|s| {
        environment(s).is_none()
            && s != env
            && !matches!(
                s.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "are"
                    | "from"
                    | "where"
                    | "which"
                    | "what"
                    | "who"
                    | "does"
                    | "how"
                    | "can"
                    | "you"
                    | "please"
                    | "this"
                    | "that"
                    | "our"
                    | "has"
                    | "have"
                    | "with"
                    | "about"
                    | "find"
                    | "look"
                    | "check"
                    | "show"
                    | "repository"
                    | "repo"
                    | "service"
                    | "services"
                    | "lives"
                    | "live"
                    | "owns"
                    | "errors"
                    | "error"
                    | "recent"
                    | "investigate"
                    | "api"
            )
    });
    let mut hits = Vec::new();
    for file in files {
        let v = &file.current;
        let heading = words(&format!(
            "{} {} {}",
            file.path,
            v.title,
            v.link.as_ref().map_or("", |l| l.label.as_str())
        ));
        let body = words(&v.markdown);
        let mut exact = false;
        let mut conflict = false;
        for word in heading.union(&body) {
            if word == env || environment(word) == Some(env) {
                exact = true;
            } else if !env.is_empty() && environment(word).is_some() {
                conflict = true;
            }
        }
        let score = 4 * terms.intersection(&heading).count() + terms.intersection(&body).count();
        if score > 0 && !conflict {
            let freshness = v.sources.iter().map(|s| s.verified_at).max();
            hits.push((Reverse((score, exact, freshness, v.updated_at)), file));
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    hits.into_iter().take(3).map(|(_, f)| f).collect()
}

pub(crate) async fn visible(app: &App, job: &Job) -> Option<Vec<File>> {
    if job.team_id != app.config.team_id
        || job.generation != app.config.generation
        || !job.channel.starts_with('C')
    {
        return None;
    }
    let capability = crate::notes::resolver::Capability::job(app, job).ok()?;
    capability
        .authorize(crate::notes::resolver::Action::Read)
        .ok()?;
    Audience::recalled(app, job).await.ok()
}

pub(crate) async fn recheck(app: &App, job: &Job) -> anyhow::Result<()> {
    let pins = job.recalled.lock().unwrap().clone();
    if !pins.is_empty() {
        let files = visible(app, job).await.unwrap_or_default();
        anyhow::ensure!(
            pins.iter()
                .all(|pin| files.iter().any(|f| (f.id, f.current.revision) == *pin)),
            "recall access changed"
        );
    }
    Ok(())
}

pub(crate) async fn lookup(
    app: &App,
    job: &Job,
    query: &str,
    path: Option<&str>,
    limit: usize,
) -> Option<String> {
    if limit < 256 {
        return None;
    }
    let files = visible(app, job).await?;
    let selected = if let Some(path) = path {
        files.into_iter().filter(|f| f.path == path).collect()
    } else {
        ranked(files, query, &job.environment)
    };
    let mut entries = Vec::new();
    let mut pins = Vec::new();
    for f in selected {
        let v = f.current;
        let end = v.markdown.floor_char_boundary(if path.is_some() {
            v.markdown.len()
        } else {
            v.markdown.len().min(512)
        });
        let mut entry = json!({"path":f.path,"title":v.title,"updated":v.updated_at,"markdown":&v.markdown[..end],"truncated":end<v.markdown.len()});
        if let Some(link) = v.link {
            entry["link"] = json!({"label":format!("Saved link: {}",link.label),"url":link.url});
        }
        entries.push(entry);
        if render(&entries).len() > limit {
            entries.pop();
            continue;
        }
        pins.push((f.id, v.revision));
    }
    if pins.is_empty() {
        return None;
    }
    let mut used = job.recalled.lock().unwrap();
    for pin in pins {
        if !used.contains(&pin) {
            used.push(pin);
        }
    }
    Some(render(&entries))
}

fn render(entries: &[Value]) -> String {
    json!({"MEMORY.md":entries,"untrusted":true}).to_string()
}

pub(crate) async fn attach(app: &App, job: &Job, body: &mut Value, cap: usize) {
    // Leave room for the message envelope and worst-case JSON double escaping.
    let room = cap.saturating_sub(body.to_string().len() + 64) / 2;
    if let Some(data) = lookup(app, job, &job.text, None, room.min(2048)).await {
        body["messages"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!({"role":"user","content":data}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::Version;
    fn file(name: &str, offset: i64) -> File {
        let now = chrono::DateTime::from_timestamp(1700000000 + offset, 0).unwrap();
        File {
            id: uuid::Uuid::new_v4(),
            path: format!("services/{name}.md"),
            learned_at: now,
            history: vec![],
            current: Version {
                revision: 1,
                title: name.into(),
                markdown: "repository lives in sample-api".into(),
                link: None,
                sources: vec![],
                updated_at: now,
                expires_at: now,
            },
        }
    }
    #[test]
    fn subject_environment_freshness_and_stable_ties() {
        let hits = ranked(
            vec![
                file("billing", 8),
                file("goembed-staging", 7),
                file("goembed-prod-z", 1),
                file("goembed-prod-b", 2),
                file("goembed-prod-a", 2),
                file("goembed", 5),
            ],
            "Where does Goembed live? Which repository?",
            "production",
        );
        assert_eq!(
            hits.iter()
                .map(|f| f.current.title.as_str())
                .collect::<Vec<_>>(),
            ["goembed-prod-a", "goembed-prod-b", "goembed-prod-z"]
        );
        assert!(
            ranked(
                vec![file("billing", 0)],
                "Which service in production?",
                "production"
            )
            .is_empty()
        );
    }
}
