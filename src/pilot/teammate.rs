//! Smart mode as a teammate: Hoot looks into messages nobody addressed to it,
//! speaks only when that helps, and changes nothing before a person says yes.
use super::*;
use uuid::Uuid;

const CREATE: &str = "http_fixture_create";

/// A Smart channel where approved changes run without asking.
async fn trusting(db: PgPool) -> Result<(Pilot, super::http::Requests)> {
    let (p, _, log) = super::http::fixture_from(Pilot::fresh(db.clone()).await?, db).await?;
    p.writes("allow").await?;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    Ok((p, log))
}

/// A message in the thread of `100.000001`, or that first post itself.
fn said(n: u32, actor: &str, text: &str) -> Event {
    let mut event = question(n, actor, text);
    event.root = "100.000001".into();
    event.ts = if n == 1 {
        event.root.clone()
    } else {
        format!("300.{n:06}")
    };
    event.mention = false;
    event
}

fn create() -> Value {
    batch(&[(
        CREATE,
        json!({"project":"p1","title":"Checkout test needs its fixture"}),
    )])
}

/// Hoot reads the message to the end and returns whether it wants to speak.
async fn hears(p: &Pilot, event: &Event, choices: &[Value]) -> Result<(Uuid, bool)> {
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(choices.iter().cloned());
    assert!(queue::admit(&p.app, event).await?);
    let read = p.take(Stage::Read).await?;
    worker::process(&p.app, &read).await?;
    assert!(p.providers.choices.lock().unwrap().is_empty());
    let speaks = sqlx::query_scalar("SELECT stage='send' FROM queue_runs WHERE id=$1")
        .bind(read.id)
        .fetch_one(&p.app.db)
        .await?;
    if speaks {
        p.step(Stage::Send).await?;
    }
    Ok((read.id, speaks))
}

async fn waits_for_approval(p: &Pilot, id: Uuid) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(id)
            .fetch_one(&p.app.db)
            .await?,
    )
}

const PROBLEM: &str = "The checkout build is red again, fixtures/checkout.json is missing";
const OFFER: &str = "The test reads a file that was renamed yesterday. Should I file an issue?";

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_offer_becomes_a_change_only_after_a_yes(db: PgPool) -> Result<()> {
    let (p, log) = trusting(db).await?;
    let answer = [smart_reply("ANSWER"), smart_reply(OFFER)];
    assert!(hears(&p, &said(1, "U1", PROBLEM), &answer).await?.1);
    assert_eq!(super::http::writes(&log), 0);
    // The answer is the first thing the channel sees of a message nobody
    // addressed to Hoot.
    assert!(p.slack.acknowledgements.lock().unwrap().is_empty());
    assert!(p.slack.statuses.lock().unwrap().is_empty());
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);

    // The yes shows the exact change to that person, although this channel
    // runs changes without asking.
    let (id, _) = hears(&p, &said(2, "U1", "yes please"), &[create()]).await?;
    assert!(waits_for_approval(&p, id).await?);
    assert_eq!(super::http::writes(&log), 0);
    assert_eq!(p.slack.acknowledgements.lock().unwrap().len(), 1);
    let wire = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    assert!(wire["messages"].to_string().contains(OFFER));

    let mut confirm = said(3, "U1", &format!("confirm {id}"));
    confirm.mention = true;
    hears(&p, &confirm, &[smart_reply("Filed.")]).await?;
    assert_eq!(super::http::writes(&log), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_problem_report_never_changes_anything_by_itself(db: PgPool) -> Result<()> {
    let (p, log) = trusting(db).await?;
    // The model goes straight for the change, first on the report and then on
    // what someone else adds to it.
    for (n, actor, text) in [(1, "U1", PROBLEM), (2, "U2", "same here, still broken")] {
        let choices = [smart_reply("ANSWER"), create()];
        let (id, _) = hears(&p, &said(n, actor, text), &choices).await?;
        assert!(waits_for_approval(&p, id).await?, "{text}");
        assert_eq!(super::http::writes(&log), 0);
    }
    // Calling Hoot by name is asking. It counts for that person in that
    // thread and for nobody else.
    let mut asked = said(3, "U1", "file an issue for this");
    asked.mention = true;
    hears(&p, &asked, &[create(), smart_reply("Filed.")]).await?;
    assert_eq!(super::http::writes(&log), 1);
    // A follow-up to a change Hoot just made for them needs no second look.
    let again = [create(), smart_reply("Filed.")];
    hears(&p, &said(4, "U1", "and one for the docs"), &again).await?;
    assert_eq!(super::http::writes(&log), 2);
    let choices = [smart_reply("ANSWER"), create()];
    let (id, _) = hears(&p, &said(5, "U2", "the docs are broken too"), &choices).await?;
    assert!(waits_for_approval(&p, id).await?);
    assert_eq!(super::http::writes(&log), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn looking_and_finding_nothing_leaves_no_trace(db: PgPool) -> Result<()> {
    let (p, log) = trusting(db).await?;
    let look = batch(&[("http_fixture_items", json!({"project":"p1"}))]);
    let choices = [smart_reply("ANSWER"), look, smart_reply("SILENT")];
    assert!(!hears(&p, &said(1, "U1", PROBLEM), &choices).await?.1);
    assert!(!log.lock().unwrap().is_empty());
    let wire = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        wire["messages"]
            .to_string()
            .contains("nobody addressed Hoot")
    );
    assert!(p.slack.acknowledgements.lock().unwrap().is_empty());
    assert!(p.slack.statuses.lock().unwrap().is_empty());
    // Nor does Hoot ask people for a post it could not read.
    let mut lost = said(2, "U1", "still red");
    lost.root = "90.000001".into();
    *p.slack.thread_page.lock().unwrap() = Some(json!({"messages":[]}));
    assert!(!hears(&p, &lost, &[smart_reply("ANSWER")]).await?.1);
    *p.slack.thread_page.lock().unwrap() = None;
    assert!(p.slack.sent.lock().unwrap().is_empty());

    // Someone who asks always gets a reply, and is never told to be quiet.
    let mut asked = said(3, "U1", "what do you think?");
    asked.mention = true;
    assert!(hears(&p, &asked, &[smart_reply("Looks flaky.")]).await?.1);
    let wire = p.providers.prompts.lock().unwrap().last().unwrap().clone();
    assert!(!wire.to_string().contains("nobody addressed Hoot"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_new_post_is_read_next_to_what_the_channel_said(db: PgPool) -> Result<()> {
    let (p, _) = trusting(db).await?;
    // Slack lists the newest message first, the current one included.
    *p.slack.recent_page.lock().unwrap() = vec![
        json!({"user":"U1","ts":"100.000001","text":"red again"}),
        json!({"user":"U3","ts":"99.000002","text":"rolled the fixture rename back"}),
        json!({"user":"U2","ts":"99.000001","text":"checkout fixtures were renamed"}),
    ];
    let answer = [
        smart_reply("ANSWER"),
        smart_reply("The rename is still in."),
    ];
    hears(&p, &said(1, "U1", "red again"), &answer).await?;
    // A reply has its own thread and does not read the channel.
    hears(&p, &said(2, "U3", "thanks all"), &[smart_reply("SILENT")]).await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let triage: Value = serde_json::from_str(asked(&prompts[0]))?;
    let around = json!([
        {"user":"U2","ts":"99.000001","text":"checkout fixtures were renamed"},
        {"user":"U3","ts":"99.000002","text":"rolled the fixture rename back"}
    ]);
    assert_eq!(triage["recent_channel_messages"], around);
    assert_eq!(triage["can_open_pull_requests"], false);
    assert_eq!(
        context(&prompts[1])[0],
        format!("untrusted_recent_channel_messages: {around}")
    );
    assert!(asked(&prompts[1]).starts_with("U1 at 100.000001: red again"));
    assert!(!prompts[2].to_string().contains("recent_channel_messages"));
    Ok(())
}
