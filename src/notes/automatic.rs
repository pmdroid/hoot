use super::*;
use serde::Deserialize;

pub(super) fn unchanged(doc: &Document, markdown: &str) -> Vec<i32> {
    let old: Vec<_> = doc.markdown.lines().collect();
    doc.automatic_lines
        .iter()
        .filter_map(|&number| {
            let text = old.get(usize::try_from(number).ok()?.checked_sub(1)?)?;
            let mut matches = markdown
                .lines()
                .enumerate()
                .filter(|(_, line)| line == text);
            let (i, _) = matches.next()?;
            matches.next().is_none().then_some(i as i32 + 1)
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
        serde_json::json!({"compact":self.markdown.len()>=12*1024,"lines":self.markdown.lines().collect::<Vec<_>>(),"automatic":self.automatic_lines})
    }
}

impl Update {
    pub(crate) async fn apply(
        self,
        app: &App,
        tx: &mut Transaction<'_, Postgres>,
        scope: &Scope,
        doc: &Document,
        speakers: &[String],
    ) -> Result<()> {
        let mut lines: Vec<String> = doc.markdown.split('\n').map(str::to_owned).collect();
        let mut managed = doc.automatic_lines.clone();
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
            if let Some(index) = fact.replace.checked_sub(1) {
                if !doc.automatic_lines.contains(&(fact.replace as i32))
                    || replaced.contains(&index)
                {
                    continue;
                }
                let Some(old) = lines.get_mut(index) else {
                    continue;
                };
                *old = line;
                replaced.push(index);
            } else {
                if lines.last().is_some_and(String::is_empty) {
                    lines.pop();
                }
                lines.push(line);
                managed.push(lines.len() as i32);
            }
        }
        let markdown = lines.join("\n");
        if markdown == doc.markdown {
            return Ok(());
        }
        let author = Author {
            actor: &app.config.bot_user_id,
            source: Source::Automatic(managed),
            kind: if replaced.is_empty() {
                "append"
            } else {
                "edit"
            },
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
