use super::*;
use crate::queue::history::daily::Note;
use serde::Deserialize;

const TARGET: usize = 12 * 1024;

pub(super) fn unchanged(doc: &Document, markdown: &str) -> Vec<(usize, String)> {
    let old: Vec<_> = doc.markdown.lines().collect();
    doc.automatic_sources
        .iter()
        .filter_map(|(number, root)| {
            let text = old.get(number.checked_sub(1)?)?;
            let mut matches = markdown
                .lines()
                .enumerate()
                .filter(|(_, line)| line == text);
            let (i, _) = matches.next()?;
            matches.next().is_none().then(|| (i + 1, root.clone()))
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    changes: Vec<Fact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    source: usize,
    #[serde(default)]
    replace: usize,
    #[serde(default)]
    historical: bool,
    text: String,
}

fn normalized(text: &str) -> String {
    text.trim()
        .trim_end_matches('.')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Document {
    pub(crate) fn numbered(&self) -> serde_json::Value {
        serde_json::json!({"compact":self.markdown.len()>=TARGET,"lines":self.markdown.lines().collect::<Vec<_>>(),"automatic":self.automatic_sources.iter().map(|(n,_)|n).collect::<Vec<_>>()})
    }
}

pub(crate) struct Prepared {
    markdown: String,
    sources: Vec<(usize, String)>,
    edited: bool,
    pub history: Vec<Note>,
}

impl Update {
    pub(crate) fn prepare(self, doc: &Document, speakers: &[String], root: &str) -> Prepared {
        let mut history = Vec::<Note>::new();
        let mut lines: Vec<String> = doc.markdown.split('\n').map(str::to_owned).collect();
        let mut managed = doc.automatic_sources.clone();
        let mut replaced = Vec::new();
        for fact in self.changes.into_iter().take(12) {
            let Some(actor) = fact.source.checked_sub(1).and_then(|i| speakers.get(i)) else {
                continue;
            };
            let text = fact.text.trim();
            if text.len() > 512
                || text.contains(['\n', '\r', '<', '>'])
                || !crate::providers::openrouter::history::valid_summary(text)
                || validate(text).is_err()
            {
                continue;
            }
            let line = format!("- {actor} — {text}");
            let key = normalized(text);
            if key.is_empty()
                || lines.iter().any(|s| {
                    let body = s.trim_start_matches("- ");
                    normalized(body.strip_prefix(&format!("{actor} — ")).unwrap_or(body)) == key
                })
            {
                continue;
            }
            if fact.historical {
                if fact.replace == 0
                    && !history
                        .iter()
                        .any(|n| normalized(&n.text) == normalized(&line))
                {
                    history.push(Note {
                        vector: vec![],
                        root: root.into(),
                        text: line,
                    });
                }
                continue;
            }
            if let Some(index) = fact.replace.checked_sub(1) {
                if !doc
                    .automatic_sources
                    .iter()
                    .any(|(n, _)| *n == fact.replace)
                    || replaced.contains(&index)
                {
                    continue;
                }
                let Some(old) = lines.get_mut(index) else {
                    continue;
                };
                *old = line;
                managed.retain(|(n, _)| *n != fact.replace);
                managed.push((fact.replace, root.into()));
                replaced.push(index);
            } else {
                if lines.len() == 1 && lines[0].is_empty() {
                    lines.pop();
                }
                lines.push(line);
                managed.push((lines.len(), root.into()));
            }
        }
        let mut size = lines.join("\n").len();
        while size > TARGET && !managed.is_empty() {
            let (number, source) = managed.remove(0);
            let Some(index) = number.checked_sub(1).filter(|i| *i < lines.len()) else {
                continue;
            };
            let text = lines.remove(index);
            size = size.saturating_sub(text.len() + 1);
            history.push(Note {
                vector: vec![],
                root: source,
                text,
            });
            for (n, _) in &mut managed {
                if *n > number {
                    *n -= 1;
                }
            }
        }
        Prepared {
            markdown: lines.join("\n"),
            sources: managed,
            edited: !replaced.is_empty(),
            history,
        }
    }
}

impl Prepared {
    pub(crate) async fn apply(
        self,
        app: &App,
        tx: &mut Transaction<'_, Postgres>,
        scope: &Scope,
        doc: &Document,
    ) -> Result<()> {
        let markdown = self.markdown;
        if markdown == doc.markdown {
            return Ok(());
        }
        let author = Author {
            actor: &app.config.bot_user_id,
            source: Source::Automatic(self.sources),
            kind: if !self.edited { "append" } else { "edit" },
        };
        scope
            .change_by(
                app,
                tx,
                doc.revision,
                Change::Replace(&markdown),
                Some(author),
            )
            .await?;
        Ok(())
    }
}
