//! Emoji and files: ways to answer besides text.
use super::*;

#[sqlx::test(migrations = "./migrations")]
async fn a_chosen_emoji_replaces_the_owl_and_stays_in_the_thread(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    *p.slack.thread_page.lock().unwrap() = Some(json!({"messages":[
        {"ts":"100.000001","user":"U1","text":"Checkout is slow"},
        {"ts":"100.000002","thread_ts":"100.000001","user":"U3","text":"I fixed it"},
    ]}));
    let calls = |arguments: &[Value]| {
        let calls: Vec<_> = arguments
            .iter()
            .enumerate()
            .map(|(n, args)| {
                json!({"id":format!("call_{n}"),"type":"function",
                    "function":{"name":"slack_react","arguments":args.to_string()}})
            })
            .collect();
        json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":calls}})
    };
    p.providers.choices.lock().unwrap().extend([
        calls(&[
            json!({"emoji":"mag"}),
            json!({"emoji":"tada","message":"100.000002"}),
            json!({"emoji":"eyes","message":"999.000001"}),
            json!({"emoji":"unknown"}),
        ]),
        smart_reply("All good."),
    ]);
    let run = p.ask(5, "U1", "Is it fixed?").await?;
    let ts: String = sqlx::query_scalar("SELECT ts FROM queue_runs WHERE id=$1")
        .bind(run)
        .fetch_one(&p.app.db)
        .await?;
    let expected = [(ts.as_str(), "mag"), (&ts, "-owl"), ("100.000002", "tada")]
        .map(|(ts, name)| (ts.to_owned(), name.to_owned()));
    assert_eq!(*p.slack.reactions.lock().unwrap(), expected);
    let prompts = p.providers.prompts.lock().unwrap();
    let last = prompts.last().unwrap().to_string();
    assert!(last.contains("not in this thread") && last.contains("no emoji with that name"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_written_file_is_posted_once_with_the_answer_and_then_forgotten(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let write = |content: &str| {
        batch(&[(
            "file_write",
            json!({"name":"tickets.csv","content":content}),
        )])
    };
    p.providers.choices.lock().unwrap().extend([
        write("id\nENG-1\n"),
        smart_reply("I saved the CSV as tickets.csv."),
    ]);
    p.slack.retry_share.store(true, Ordering::Relaxed);
    let run = p.ask(1, "U1", "Send me the tickets as a CSV").await?;
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    assert_eq!(
        p.slack.sent.lock().unwrap()[0].3,
        "I saved the CSV as tickets.csv."
    );
    {
        let shared = p.slack.shared.lock().unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].1, "tickets.csv");
        assert_eq!(shared[0].2, b"id\nENG-1\n");
    }
    assert_eq!(crate::files::waiting(&p.app, run).await?, 0);

    // The answer still goes out when Slack refuses the file.
    p.slack.missing_files_scope.store(true, Ordering::Relaxed);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([write("id\nENG-2\n"), smart_reply("Here they are again.")]);
    p.ask(2, "U1", "Send me the tickets as a CSV again").await?;
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    assert_eq!(p.slack.shared.lock().unwrap().len(), 1);
    let notices = p.slack.ephemerals.lock().unwrap();
    assert!(notices.last().unwrap().2.contains("files:write"));
    Ok(())
}
