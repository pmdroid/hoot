use super::*;
use crate::{Event, fixtures};
use axum::{
    Json, Router,
    extract::{Path, Query},
    routing::get,
};
use serde_json::json;
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const ROOT: &str = "1700000000.000001";
const REPLY: &str = "1700000001.000002";
const LINK: &str =
    "https://team.slack.com/archives/C3/p1700000001000002?thread_ts=1700000000.000001&cid=C3";
const COMMAND: &str = "Answer the question in this other thread";

#[test]
fn accepts_only_one_direct_destination() {
    assert!(link::request("Answer in French").is_none());
    assert!(link::request(&format!("What happened in {LINK}?")).is_none());
    let raw = format!("Please {COMMAND}: <{}>", LINK.replace('&', "&amp;"));
    let link = Link::parse(link::request(&raw).unwrap()).unwrap();
    assert_eq!(link.ts, REPLY);
    assert_eq!(link.parent.as_deref(), Some(ROOT));
    for prefix in [
        "> ",
        "&gt; ",
        "Note: ",
        "Tool result: ",
        "`",
        "\"",
        "What about ",
        "He said ",
    ] {
        assert!(link::request(&format!("{prefix}{raw}")).is_none());
    }
    for bad in [
        LINK.replace("https", "http"),
        LINK.replace("team.", "evil@team."),
        LINK.replace(".com/", ".com.evil/"),
        LINK.replace(".com/", ".com:443/"),
        LINK.replace("team.slack.com", "127.0.0.1"),
        LINK.replace("/C3/", "/D3/"),
        LINK.replace("archives", "foo/../archives"),
        LINK.replace("cid=C3", "cid=C4"),
        LINK.replace("C3/", "C3%2f/"),
        format!("{LINK}&cid=C3"),
        format!("{LINK} {LINK}"),
        format!("<{LINK}|label>"),
        format!("{LINK}#evil"),
        format!("{LINK} <@U3>"),
        format!("{LINK}&next=https://example.com"),
    ] {
        assert!(Link::parse(&bad).is_none())
    }
}

type Page = Arc<Mutex<Value>>;

async fn stub() -> (Client, Page) {
    let (client, page, _) = server(false).await;
    (client, page)
}

async fn server(unknown: bool) -> (Client, Page, Arc<Mutex<Vec<Value>>>) {
    let posts = Arc::new(Mutex::new(Vec::new()));
    let capture = posts.clone();
    let page = Arc::new(Mutex::new(json!({"ok":true,"messages":[
        {"type":"message","user":"U1","text":"root","ts":ROOT},
        {"type":"message","user":"U3","text":"question","ts":REPLY,"thread_ts":ROOT}
    ]})));
    let state = page.clone();
    let router=Router::new().route("/{method}",get(move |Path(method):Path<String>,Query(q):Query<HashMap<String,String>>|{
        let state=state.clone();
        async move {
            let channel=&q["channel"];
            let data=state.lock().unwrap().clone();
            let response=match method.as_str() {
                "chat.getPermalink"=>{
                    let url=if q["message_ts"]==REPLY {LINK.to_string()} else {format!("https://team.slack.com/archives/C3/p{}",ROOT.replace('.',""))};
                    json!({"ok":true,"channel":channel,"permalink":url.replace("C3",channel)})
                }
                "conversations.replies" if q["ts"]==ROOT=>data,
                "conversations.replies"=>json!({"ok":true,"messages":[data["original"]]}),
                "conversations.history" if q["latest"]==ROOT=>data,
                "conversations.history"=>json!({"ok":true,"messages":[data["original"]]}),
                _=>json!({"ok":false})
            };
            Json(response)
        }
    }).post(move |Path(method):Path<String>,Json(body):Json<Value>|{
        let capture=capture.clone();
        async move {
            let response=match method.as_str() {
                "chat.postEphemeral"=>json!({"ok":true}),
                "chat.postMessage" if !unknown=>json!({"ok":true,"channel":body["channel"],"ts":POSTED}),
                _=>json!({})
            };
            capture.lock().unwrap().push(body);
            Json(response)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = crate::slack::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        Arc::new(fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (client, page, posts)
}

#[tokio::test]
async fn canonical_workspace_root_and_exact_read_fail_closed() {
    let (client, page) = stub().await;
    let mut job = fixtures::job(ROOT);
    job.ts = "1700000100.000001".into();
    job.channel = "C3".into();
    for url in [LINK, LINK.split_once('?').unwrap().0] {
        assert_eq!(
            client
                .canonical(&Link::parse(url).unwrap())
                .await
                .as_deref(),
            Some(ROOT)
        );
    }
    for bad in [
        LINK.replace("team.", "foreign."),
        LINK.replace(ROOT, "1700000000.000002"),
    ] {
        assert!(
            client
                .canonical(&Link::parse(&bad).unwrap())
                .await
                .is_none()
        );
    }
    assert_eq!(
        client.question(&job, REPLY).await.unwrap().0["text"],
        "question"
    );
    let original = page.lock().unwrap().clone();
    let reply = &original["messages"][1];
    for invalid in [
        json!({"ok":false,"error":"missing_scope"}),
        json!({"ok":true,"messages":[reply,reply]}),
        json!({"ok":true,"messages":[]}),
    ] {
        *page.lock().unwrap() = invalid;
        assert!(client.question(&job, REPLY).await.is_none());
    }
    for (field, value) in [
        ("thread_ts", "1700000000.000009"),
        ("team", "T2"),
        ("subtype", "tombstone"),
        ("channel", "C4"),
    ] {
        let mut bad = original.clone();
        bad["messages"][1][field] = json!(value);
        *page.lock().unwrap() = bad;
        assert!(client.question(&job, REPLY).await.is_none());
    }
}

async fn admitted(db: PgPool, text: String) -> (App, Job, Arc<fixtures::FakeSlack>) {
    let mut app = fixtures::app(db).await;
    let slack = Arc::new(fixtures::FakeSlack::default());
    app.slack = slack.clone();
    sqlx::query("UPDATE workspace SET active=true,reply_mode='threads',channel='C1',org='northstar',project='checkout',project_id='42',sentry_key_revision=1,environment='production',model='google/flash',tools=true")
        .execute(&app.db).await.unwrap();
    crate::settings::fixture_connection(&app, "sentry")
        .await
        .unwrap();
    fixtures::activate_channel(&app).await;
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
        SELECT team_id,generation,'C3','other',true,scope_revision+1,reply_mode,pending_sources FROM workspace")
        .execute(&app.db).await.unwrap();
    let event = Event {
        team_id: "T1".into(),
        event_id: "E1".into(),
        channel: "C1".into(),
        actor: "U2".into(),
        ts: "1700000100.000001".into(),
        root: "1700000100.000001".into(),
        mention: true,
        text,
    };
    assert!(queue::admit(&app, &event).await.unwrap());
    let job = queue::claim(&app).await.unwrap().unwrap();
    (app, job, slack)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn scoped_reply_rechecks_both_sides(db: PgPool) {
    let (app, job, slack) = admitted(db, format!("{COMMAND} {LINK}")).await;
    let (client, page) = stub().await;
    let reference = issue(&app, &job, &client).await.unwrap();
    assert!(Uuid::parse_str(serde_json::to_value(reference).unwrap().as_str().unwrap()).is_ok());
    let target = reference.lookup(&app, &job, &client).await.unwrap();
    assert_eq!(target.root, ROOT);
    assert_eq!(target.question["ts"], REPLY);
    assert_eq!(target.context["root"]["ts"], ROOT);
    assert_ne!(target.revision, job.scope_revision);
    assert_eq!(job.channel, "C1");
    let mut forged = job.clone();
    forged.actor = "U1".into();
    assert!(reference.lookup(&app, &forged, &client).await.is_none());
    forged = job.clone();
    forged.text = job.text.replace("C3", "C1");
    assert!(issue(&app, &forged, &client).await.is_none());
    for only in ["C1", "C3"] {
        *slack.channel_members.lock().unwrap() = Some(vec![(only.into(), job.actor.clone())]);
        if only == "C1" {
            // Membership of the destination is asked of Slack on every lookup.
            assert!(reference.lookup(&app, &job, &client).await.is_none());
        }
        // Membership of the requester's own channel is verified once per
        // lease and reused for up to 30 seconds within it. The next lease, a
        // job without a verified audience, asks Slack again for both sides.
        let mut renewed = job.clone();
        renewed.audience = Default::default();
        assert!(reference.lookup(&app, &renewed, &client).await.is_none());
    }
    *slack.channel_members.lock().unwrap() = None;
    let mut renewed = job.clone();
    renewed.audience = Default::default();
    assert!(reference.lookup(&app, &renewed, &client).await.is_some());
    for channel in ["C1", "C3"] {
        for active in [false, true] {
            sqlx::query("UPDATE channel_settings SET active=$1 WHERE channel=$2")
                .bind(active)
                .bind(channel)
                .execute(&app.db)
                .await
                .unwrap();
            assert_eq!(
                reference.lookup(&app, &job, &client).await.is_some(),
                active
            );
        }
    }
    sqlx::query("UPDATE channel_grants SET approved=false WHERE channel='C3'")
        .execute(&app.db)
        .await
        .unwrap();
    assert!(reference.lookup(&app, &job, &client).await.is_none());
    sqlx::query("UPDATE channel_grants SET approved=true WHERE channel='C3'")
        .execute(&app.db)
        .await
        .unwrap();
    assert!(reference.lookup(&app, &job, &client).await.is_some());
    job.recalled.lock().unwrap().push((Uuid::new_v4(), 1));
    assert!(reference.lookup(&app, &job, &client).await.is_none());
    job.recalled.lock().unwrap().clear();
    page.lock().unwrap()["messages"][1]["reactions"] = json!([{"name":"wave"}]);
    assert!(reference.lookup(&app, &job, &client).await.is_some());
    let original = page.lock().unwrap().clone();
    page.lock().unwrap()["messages"][1]["text"] = json!("edited");
    assert!(reference.lookup(&app, &job, &client).await.is_none());
    page.lock().unwrap()["messages"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(reference.lookup(&app, &job, &client).await.is_none());
    *page.lock().unwrap() = original;
    sqlx::query("INSERT INTO queue_threads(team_id,generation,channel,scope_revision,root,muted)
        SELECT team_id,generation,channel,scope_revision,$1,true FROM channel_settings WHERE channel='C3'")
        .bind(ROOT).execute(&app.db).await.unwrap();
    assert!(reference.lookup(&app, &job, &client).await.is_none());
    sqlx::query("UPDATE queue_threads SET muted=false")
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE channel_settings SET scope_revision=scope_revision+1 WHERE channel='C3'")
        .execute(&app.db)
        .await
        .unwrap();
    assert!(reference.lookup(&app, &job, &client).await.is_none());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn picker_same_channel_second_root_and_expiry(db: PgPool) {
    let (app, job, _) = admitted(db, COMMAND.into()).await;
    let (client, _) = stub().await;
    let mut p = json!({"type":"block_actions","team":{"id":"T1"},"api_app_id":"A1",
        "container":{"type":"message","channel_id":"C1"},"message":{"user":"UHOOT"},"user":{"id":"U1"},
        "actions":[{"type":"static_select","action_id":"hoot_handoff","block_id":format!("handoff:{}",job.id),
        "selected_option":{"value":"https://team.slack.com/archives/C1/p1700000000000001"}}]});
    selection(&app, &p).await.unwrap();
    assert!(issue(&app, &job, &client).await.is_none());
    p["user"]["id"] = json!("U2");
    selection(&app, &p).await.unwrap();
    let reference = issue(&app, &job, &client).await.unwrap();
    let target = reference.lookup(&app, &job, &client).await.unwrap();
    assert_eq!(target.question["ts"], ROOT);
    assert_eq!(target.channel, job.channel);
    assert_ne!(target.root, job.root);
    sqlx::query("UPDATE handoff_destinations SET expires_at=now()")
        .execute(&app.db)
        .await
        .unwrap();
    assert!(reference.lookup(&app, &job, &client).await.is_none());
}

const POSTED: &str = "1700000200.000001";

#[test]
fn explicit_human_requests_only() {
    let mut job = fixtures::job(ROOT);
    job.text = format!("Reply to this question in <{LINK}> with what we found");
    job.mention = true;
    assert!(requested(&job));
    assert_eq!(
        Link::parse(link::request(&job.text).unwrap()).unwrap().ts,
        REPLY
    );
    job.mention = false;
    assert!(!requested(&job));
    job.mention = true;
    for prefix in [
        "> ",
        "Tool output: ",
        "He said ",
        "`",
        "What does this mean? ",
    ] {
        job.text = format!("{prefix}Reply to this question in {LINK}");
        assert!(!requested(&job));
    }
}

fn action(id: Uuid, actor: &str, verb: &str) -> Value {
    json!({"type":"block_actions","team":{"id":"T1"},"api_app_id":"A1",
    "container":{"type":"message","channel_id":"C1","is_ephemeral":true},"user":{"id":actor},
    "actions":[{"type":"button","action_id":verb,"block_id":format!("approval:{id}"),"value":id}]})
}

async fn transfer(db: PgPool, cross: bool) -> anyhow::Result<()> {
    let (app, slack, providers) = crate::pilot::handoff_app(db).await?;
    let (client, page, posts) = server(cross).await;
    let channel = if cross { "C3" } else { "C1" };
    let command = if cross {
        "Continue the investigation in"
    } else {
        "Reply to this question in"
    };
    if cross {
        sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,approved,connection_revision)
            SELECT team_id,generation,channel,scope_revision,'sentry','extra','read','{}',true,1 FROM channel_settings WHERE channel='C3'")
            .execute(&app.db).await?;
    }
    let prior = Event {
        team_id: "T1".into(),
        event_id: "E0".into(),
        channel: "C1".into(),
        actor: "U2".into(),
        ts: "1700000090.000001".into(),
        root: "1700000090.000001".into(),
        mention: true,
        text: "unrelated-source-history".into(),
    };
    assert!(queue::admit(&app, &prior).await?);
    let read = queue::claim(&app).await?.unwrap();
    queue::complete(&app, &read, "source-finding").await?;
    let send = queue::claim(&app).await?.unwrap();
    assert!(queue::mark_sending(&app, &send).await?);
    queue::confirm(&app, &send, "1700000091.000001").await?;
    let event = Event {
        team_id: "T1".into(),
        event_id: "E1".into(),
        channel: "C1".into(),
        actor: "U2".into(),
        ts: "1700000100.000001".into(),
        root: prior.root,
        mention: true,
        text: format!("{command} {}", LINK.replace("C3", channel)),
    };
    page.lock().unwrap()["original"] = json!({"type":"message","user":"U2","ts":event.ts,"thread_ts":event.root,"text":format!("<@UHOOT> {}",event.text)});
    assert!(queue::admit(&app, &event).await?);
    assert!(!queue::admit(&app, &event).await?);
    let job = queue::claim(&app).await?.unwrap();
    outbox::handle_with(&app, &job, &client).await?;
    let preview = posts.lock().unwrap()[0].clone();
    assert_eq!(preview["user"], "U2");
    assert_eq!(preview["channel"], "C1");
    assert!(
        providers.prompts.lock().unwrap()[0]
            .to_string()
            .contains("question")
    );
    let input = providers.prompts.lock().unwrap()[0].to_string();
    assert!(!input.contains("unrelated-source-history"));
    assert_eq!(input.contains("source-finding"), !cross);
    let id: Uuid = serde_json::from_value(preview["blocks"][2]["elements"][0]["value"].clone())?;
    click(&app, &action(id, "U1", "handoff_send")).await?;
    assert!(queue::claim(&app).await?.is_none());
    let approve = action(id, "U2", "handoff_send");
    tokio::try_join!(click(&app, &approve), click(&app, &approve))?;
    click(&app, &action(id, "U2", "handoff_cancel")).await?;
    let (a, b) = tokio::try_join!(queue::claim(&app), queue::claim(&app))?;
    let job = a.xor(b).unwrap();
    outbox::handle_with(&app, &job, &client).await?;
    let post = posts.lock().unwrap()[1].clone();
    assert_eq!(post["channel"], channel);
    assert_eq!(post["thread_ts"], ROOT);
    assert_eq!(post["blocks"][0], preview["blocks"][1]);
    click(&app, &approve).await?;
    if cross {
        assert!(queue::claim(&app).await?.is_none());
        assert!(!queue::confirm_echo(&app, "T1", 1, "C1", ROOT, id, POSTED).await?);
        assert!(queue::confirm_echo(&app, "T1", 1, channel, ROOT, id, POSTED).await?);
    }
    assert!(!queue::confirm_echo(&app, "T1", 1, channel, ROOT, id, POSTED).await?);
    let receipt = queue::claim(&app).await?.unwrap();
    outbox::handle_with(&app, &receipt, &client).await?;
    assert_eq!(slack.ephemerals.lock().unwrap().len(), 1);
    assert_eq!(posts.lock().unwrap().len(), 2);
    let follow = Event {
        actor: "U1".into(),
        event_id: "E2".into(),
        channel: channel.into(),
        root: ROOT.into(),
        ts: "1700000300.000001".into(),
        text: "What next?".into(),
        ..event
    };
    assert!(queue::admit(&app, &follow).await?);
    let next = queue::claim(&app).await?.unwrap();
    assert!(queue::history(&app, &next).await?.is_empty());
    let summary = continuation(&app, &next).await?;
    assert_eq!(summary.is_some(), cross);
    if let Some(summary) = summary {
        assert_eq!(summary.answer, post["blocks"][0]["text"]["text"]);
        assert!(summary.question.is_empty() && summary.actor.is_empty());
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn one_off_same_channel(db: PgPool) -> anyhow::Result<()> {
    transfer(db, false).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn cross_channel_echo_and_continuation(db: PgPool) -> anyhow::Result<()> {
    transfer(db, true).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn cancelled_stale_and_expired_previews_never_dispatch(db: PgPool) -> anyhow::Result<()> {
    let (app, slack, _) = crate::pilot::handoff_app(db).await?;
    for (n, case) in [
        "cancel",
        "expiry",
        "edit",
        "source",
        "membership",
        "mute",
        "grants",
    ]
    .into_iter()
    .enumerate()
    {
        let (client, page, posts) = server(false).await;
        let ts = format!("170000010{n}.000001");
        let event = Event {
            team_id: "T1".into(),
            event_id: format!("E{n}"),
            channel: "C1".into(),
            actor: "U2".into(),
            ts: ts.clone(),
            root: ts,
            mention: true,
            text: format!("{COMMAND} {LINK}"),
        };
        page.lock().unwrap()["original"] = json!({"type":"message","user":"U2","ts":event.ts,"text":format!("<@UHOOT> {}",event.text)});
        assert!(queue::admit(&app, &event).await?);
        let job = queue::claim(&app).await?.unwrap();
        outbox::handle_with(&app, &job, &client).await?;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM handoff_destinations WHERE run_id=$1")
            .bind(job.id)
            .fetch_one(&app.db)
            .await?;
        match case {
            "cancel" => click(&app, &action(id, "U2", "handoff_cancel")).await?,
            "expiry" => {
                sqlx::query("UPDATE handoff_destinations SET expires_at=now() WHERE id=$1")
                    .bind(id)
                    .execute(&app.db)
                    .await?;
            }
            "edit" => page.lock().unwrap()["messages"][1]["text"] = json!("changed"),
            "source" => page.lock().unwrap()["original"]["edited"] = json!({"ts":POSTED}),
            "membership" => {
                *slack.channel_members.lock().unwrap() =
                    Some(vec![("C1".into(), "U2".into()), ("C3".into(), "U1".into())])
            }
            "mute" => {
                sqlx::query("UPDATE queue_threads SET muted=true WHERE root=$1")
                    .bind(&job.root)
                    .execute(&app.db)
                    .await?;
            }
            "grants" => {
                sqlx::query("UPDATE channel_grants SET approved=false WHERE channel='C3'")
                    .execute(&app.db)
                    .await?;
            }
            _ => unreachable!(),
        }
        click(&app, &action(id, "U2", "handoff_send")).await?;
        if case == "expiry" {
            assert!(queue::claim(&app).await?.is_none());
        } else {
            let job = queue::claim(&app).await?.unwrap();
            let result = outbox::handle_with(&app, &job, &client).await;
            if case != "cancel" {
                assert!(result.is_err());
                queue::cancel(&app, &job).await?;
            } else {
                result?;
            }
        }
        *slack.channel_members.lock().unwrap() = None;
        assert_eq!(posts.lock().unwrap().len(), 1);
    }
    Ok(())
}
