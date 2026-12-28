use super::*;
use crate::{Event, fixtures::FakeSlack};
use sqlx::PgPool;
use std::sync::{Arc, atomic::Ordering};

async fn running(pool: PgPool) -> Result<(App, Job, Arc<FakeSlack>)> {
    let mut app = crate::fixtures::app(pool).await;
    let slack = Arc::new(FakeSlack::default());
    app.slack = slack.clone();
    sqlx::query(
        "UPDATE workspace SET active=true, reply_mode='threads', channel='C1',
            model='google/flash', tools=true WHERE team_id='T1'",
    )
    .execute(&app.db)
    .await?;
    crate::fixtures::activate_channel(&app).await;
    let event = Event {
        team_id: "T1".into(),
        event_id: "E1".into(),
        actor: "U1".into(),
        channel: "C1".into(),
        root: "1.0".into(),
        ts: "1.0".into(),
        text: "Question".into(),
        mention: true,
    };
    assert!(queue::admit(&app, &event).await?);
    let job = queue::claim(&app).await?.expect("one job");
    Ok((app, job, slack))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_same_message_is_posted_once(pool: PgPool) -> Result<()> {
    let (app, job, slack) = running(pool).await?;
    let first = post(&app, &job, "Looking now.").await?;
    assert_eq!(post(&app, &job, "Looking now.").await?, first);
    assert_eq!(slack.plan_posts.lock().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_unconfirmed_post_is_never_repeated_or_edited(pool: PgPool) -> Result<()> {
    let (app, job, slack) = running(pool).await?;
    slack.lost.store(true, Ordering::Relaxed);
    assert!(matches!(
        post(&app, &job, "Looking now.").await?,
        Outcome::Refused(_)
    ));
    assert!(matches!(
        post(&app, &job, "Looking now.").await?,
        Outcome::Refused(_)
    ));
    assert_eq!(slack.plan_posts.lock().unwrap().len(), 1);
    assert!(matches!(
        edit(&app, &job, "300.000001", "Found it.", "cause", None).await?,
        Outcome::Refused(_)
    ));
    assert!(slack.updates.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_edit_is_marked_and_recorded(pool: PgPool) -> Result<()> {
    let (app, job, slack) = running(pool).await?;
    let Outcome::Done(handle) = post(&app, &job, "It is the cache.").await? else {
        panic!("not posted");
    };
    let done = edit(
        &app,
        &job,
        &handle,
        "It is the queue.",
        "wrong cause",
        Some("the <cache>"),
    )
    .await?;
    assert_eq!(done, Outcome::Done(handle));
    let sent = slack.updates.lock().unwrap()[0].to_string();
    assert!(
        sent.contains("Edited: ~the &lt;cache&gt;~ wrong cause"),
        "{sent}"
    );
    let version: i32 = sqlx::query_scalar("SELECT version FROM slack_messages")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(version, 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_stopped_run_neither_posts_nor_edits(pool: PgPool) -> Result<()> {
    let (app, job, slack) = running(pool).await?;
    let Outcome::Done(handle) = post(&app, &job, "Looking now.").await? else {
        panic!("not posted");
    };
    queue::cancel(&app, &job).await?;
    let _ = post(&app, &job, "Late.").await;
    let _ = edit(&app, &job, &handle, "Late edit.", "late", None).await;
    assert_eq!(slack.plan_posts.lock().unwrap().len(), 1);
    assert!(slack.updates.lock().unwrap().is_empty());
    Ok(())
}
