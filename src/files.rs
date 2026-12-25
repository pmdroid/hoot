//! Text files the agent writes and Hoot posts in the thread with the answer.
//! They are kept encrypted between the run and its delivery, never longer.
use crate::{App, Job, queue, types::FileError, visuals};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(crate) const TOOL: &str = "file_write";
/// Files one answer may carry, and how often the tool may run.
pub(crate) const MAX_FILES: usize = 5;
pub(crate) const MAX_WRITES: usize = 10;
/// Combined bytes of all files of one answer.
pub(crate) const MAX_BYTES: usize = 200_000;

/// Plain text only. A browser or a desktop would run some other formats.
const TYPES: [&str; 28] = [
    "csv", "tsv", "md", "txt", "json", "jsonl", "yaml", "yml", "toml", "xml", "ini", "sql", "log",
    "diff", "patch", "py", "js", "ts", "tsx", "jsx", "rs", "go", "rb", "java", "kt", "swift", "sh",
    "css",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    name: String,
    content: String,
}

fn named(name: &str) -> bool {
    let ending = name.rsplit_once('.').map(|(_, end)| end);
    name.len() <= 80
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && ending.is_some_and(|end| TYPES.contains(&end.to_ascii_lowercase().as_str()))
}

/// Keep one file for this answer. Writing a name again replaces the file.
pub(crate) fn write(files: &mut Vec<Written>, request: crate::tools::File) -> Value {
    let refused = |reason: &str| json!({"status":"not_written","reason":reason});
    if !named(&request.name) {
        return refused(&format!(
            "Use a short name with letters, digits, dots, dashes or underscores and one of these endings: {}.",
            TYPES.join(", ")
        ));
    }
    let content = request.content;
    if content.trim().is_empty() || content.contains('\0') {
        return refused("The file needs text content.");
    }
    let same = |file: &Written| file.name.eq_ignore_ascii_case(&request.name);
    let others: usize = files
        .iter()
        .filter(|file| !same(file))
        .map(|file| file.content.len())
        .sum();
    if others + content.len() > MAX_BYTES {
        return refused("All files of one answer may hold 200 KB together.");
    }
    if !files.iter().any(same) && files.len() == MAX_FILES {
        return refused("One answer can carry at most 5 files.");
    }
    let bytes = content.len();
    files.retain(|file| !same(file));
    files.push(Written {
        name: request.name.clone(),
        content,
    });
    json!({"status":"written","name":request.name,"bytes":bytes,
        "note":"Hoot posts it in this thread with your answer. Say in one sentence what it holds."})
}

/// Keep the files until the answer goes out.
pub(crate) async fn save(
    tx: &mut sqlx::PgConnection,
    app: &App,
    job: &Job,
    files: &[Written],
) -> Result<()> {
    // A recovered run writes its files again.
    sqlx::query("DELETE FROM run_files WHERE run_id=$1")
        .bind(job.id)
        .execute(&mut *tx)
        .await?;
    for (position, file) in (0i32..).zip(files) {
        let sealed = visuals::seal(&app.config, job.id, &file.name, file.content.as_bytes())?;
        let saved = sqlx::query(
            "INSERT INTO run_files(run_id,name,position,team_id,generation,key_id,sealed,expires_at)
             SELECT id,$2,$3,team_id,generation,$4,$5,expires_at FROM queue_runs
             WHERE id=$1 AND stage='send' AND proposal IS NULL AND handoff_evidence",
        )
        .bind(job.id)
        .bind(&file.name)
        .bind(position)
        .bind(&app.config.key_id)
        .bind(sealed)
        .execute(&mut *tx)
        .await?;
        ensure!(saved.rows_affected() == 1, "read lease lost");
    }
    Ok(())
}

/// Post the files before the answer. Each one is taken out of the database
/// first, so a crash can lose a file but never posts it twice.
pub(crate) async fn deliver(app: &App, job: &Job) -> Result<()> {
    let mut lost = Vec::new();
    let mut scope = false;
    loop {
        let next: Option<(String, String, Vec<u8>)> = sqlx::query_as(
            "DELETE FROM run_files f USING queue_runs r
             WHERE r.id=$1 AND r.token=$2 AND r.stage='send' AND r.handoff_evidence AND r.proposal IS NULL AND r.lease_until>clock_timestamp()
               AND f.run_id=r.id AND f.expires_at>clock_timestamp()
               AND f.position=(SELECT min(position) FROM run_files WHERE run_id=$1)
             RETURNING f.name,f.key_id,f.sealed",
        )
        .bind(job.id)
        .bind(job.token)
        .fetch_optional(&app.db)
        .await?;
        let Some((name, key, sealed)) = next else {
            break;
        };
        let sent = match visuals::open(&app.config, &key, job.id, &name, &sealed) {
            Ok(data) => {
                queue::guard(app, job, async {
                    for delay in [1, 2] {
                        let result = app.slack.share_file(job, &name, data.clone()).await;
                        if result != Err(FileError::Retry) {
                            return result;
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        if crate::worker::authorized(app, job, &[crate::Operation::Deliver])
                            .await
                            .is_err()
                        {
                            return Err(FileError::Failed);
                        }
                    }
                    app.slack.share_file(job, &name, data).await
                })
                .await?
            }
            Err(_) => Err(FileError::Failed),
        };
        tracing::info!(
            event = "file.post",
            outcome = if sent.is_ok() { "sent" } else { "failed" },
            reason = sent.err().map(FileError::reason),
            run_id = %job.id,
            "file posted with the answer"
        );
        if let Err(error) = sent {
            scope |= error == FileError::MissingScope;
            lost.push(format!("`{name}`"));
        }
    }
    if !lost.is_empty() {
        let help = if scope {
            "Ask a Slack admin to add the files:write scope to Hoot, then ask again."
        } else {
            "Check the thread, and ask again if a file is missing."
        };
        let text = format!(
            "I couldn’t confirm that {} was posted. {help}",
            lost.join(", ")
        );
        let _ = app
            .slack
            .ephemeral(&job.channel, &job.actor, Some(&job.root), &text)
            .await;
    }
    Ok(())
}

/// The stored files of a run, for tests.
#[cfg(test)]
pub(crate) async fn waiting(app: &App, run: uuid::Uuid) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM run_files WHERE run_id=$1")
            .bind(run)
            .fetch_one(&app.db)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, content: &str) -> crate::tools::File {
        crate::tools::File {
            name: name.into(),
            content: content.into(),
        }
    }

    #[test]
    fn files_are_named_text_and_a_second_write_replaces_the_first() {
        let mut files = Vec::new();
        assert_eq!(
            write(&mut files, file("report.csv", "a,b"))["status"],
            "written"
        );
        write(&mut files, file("Report.csv", "c,d,e"));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].content, "c,d,e");
        for (name, content) in [
            ("page.html", "x"),
            ("logo.svg", "x"),
            ("run.exe", "x"),
            ("../secret.txt", "x"),
            (".env", "x"),
            ("no_ending", "x"),
            ("empty.txt", " \n"),
            ("nul.txt", "a\0b"),
        ] {
            let reply = write(&mut files, file(name, content));
            assert_eq!(reply["status"], "not_written", "{name}");
        }
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn one_answer_has_a_bounded_number_and_size_of_files() {
        let mut files = Vec::new();
        for n in 0..MAX_FILES {
            write(&mut files, file(&format!("{n}.txt"), "text"));
        }
        assert_eq!(
            write(&mut files, file("more.txt", "text"))["status"],
            "not_written"
        );
        let long = "x".repeat(MAX_BYTES);
        assert_eq!(
            write(&mut files, file("0.txt", &long))["status"],
            "not_written"
        );
        assert_eq!(files.len(), MAX_FILES);
    }
}
