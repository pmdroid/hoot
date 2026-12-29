use super::ingress::{Incoming, parse, slack_url};
use super::*;

const ROOT: &str = "1731234710.123456";
const TS: &str = "1731234720.654321";

fn source() -> Vec<crate::Grant> {
    Vec::new()
}

fn human() -> Value {
    json!({"type":"event_callback","team_id":"T1","api_app_id":"A1","event_id":"Ev01",
        "event":{"type":"app_mention","channel":"C1","user":"U2","team":"T1","text":"<@UHOOT> checkout status","ts":ROOT}})
}

fn incoming(payload: &Value) -> Option<Incoming> {
    parse(payload, "T1", "A1", "UHOOT")
}

fn echo(id: Uuid) -> Value {
    let mut payload = human();
    let mut body = reply(
        id,
        "U2",
        "C1",
        ROOT,
        "all clear",
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    body.as_object_mut().unwrap().extend(
        json!({
            "type":"message","ts":TS,"user":"UHOOT","app_id":"A1","bot_id":"B1"
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    payload["event"] = body;
    payload["event_id"] = json!("Ev02");
    payload
}

#[test]
fn mention_and_message_topics_use_the_same_message_identity() {
    let mut payload = human();
    for kind in ["app_mention", "message"] {
        payload["event"]["type"] = json!(kind);
        let Some(Incoming::Human(e)) = incoming(&payload) else {
            panic!()
        };
        assert!(e.mention);
        assert_eq!(e.text, "checkout status");
        assert_eq!(e.ts, ROOT);
        assert_eq!(e.root, ROOT);
        assert_eq!(e.actor, "U2");
    }
    payload["event"] = json!({"type":"message","user":"U3","channel":"C1",
        "channel_type":"channel","ts":TS,"thread_ts":ROOT,"text":"what changed?"});
    let Some(Incoming::Human(e)) = incoming(&payload) else {
        panic!()
    };
    assert!(!e.mention);
    assert_eq!(e.actor, "U3");
    assert_eq!(e.ts, TS);
    assert_eq!(e.root, ROOT);
}

#[test]
fn agent_session_stopped_requires_signed_event_shape_and_accepts_empty_streams() {
    let payload = json!({"type":"event_callback","team_id":"T1","api_app_id":"A1","event_id":"EvStop",
        "event":{"type":"agent_session_stopped","channel":"C1","thread_ts":ROOT,
        "event_ts":TS,"user":"U2","streaming_message_ts":[]}});
    assert!(
        matches!(incoming(&payload), Some(Incoming::Stopped { channel, root, actor, event_id, event_ts })
        if channel=="C1" && root==ROOT && actor=="U2" && event_id=="EvStop" && event_ts==TS)
    );
    for (field, value) in [
        ("channel", json!("D1")),
        ("thread_ts", json!("bad")),
        ("event_ts", json!("bad")),
        ("user", json!("UHOOT")),
        ("streaming_message_ts", json!(["bad"])),
        ("streaming_message_ts", json!("bad")),
    ] {
        let mut bad = payload.clone();
        bad["event"][field] = value;
        assert!(incoming(&bad).is_none(), "{field}");
    }
    let mut missing = payload.clone();
    missing["event"]
        .as_object_mut()
        .unwrap()
        .remove("streaming_message_ts");
    assert!(incoming(&missing).is_some());
}

/// A made-up alert, the way an incoming webhook posts one.
fn alert() -> Value {
    let mut payload = human();
    payload["event"] = json!({"type":"message","subtype":"bot_message","bot_id":"B2","channel":"C1",
        "channel_type":"channel","ts":ROOT,"text":"","attachments":[
            {"title":"Checkout errors","text":"42 timeouts in 5 minutes","fallback":"alert"}]});
    payload
}

#[test]
fn posts_from_other_apps_arrive_as_data_from_that_app() {
    let Some(Incoming::Human(e)) = incoming(&alert()) else {
        panic!()
    };
    assert_eq!((&*e.actor, &*e.root, &*e.ts), ("B2", ROOT, ROOT));
    assert_eq!(e.text, "Checkout errors\n42 timeouts in 5 minutes\nalert");
    assert!(e.automated() && !e.mention);

    // A bot user has a member ID too. Naming Hoot is no mention from an app.
    let mut post = alert();
    post["event"] = json!({"type":"message","user":"U9","bot_id":"B2","app_id":"A2","team":"T1",
        "bot_profile":{"app_id":"A2"},"channel":"C1","ts":TS,"thread_ts":ROOT,
        "text":"<@UHOOT> build 7 passed"});
    let Some(Incoming::Human(e)) = incoming(&post) else {
        panic!()
    };
    assert_eq!((&*e.actor, &*e.root, &*e.ts), ("B2", ROOT, TS));
    assert!(!e.mention);

    for (field, value) in [
        // Hoot's own posts, however Slack describes them.
        ("user", json!("UHOOT")),
        ("app_id", json!("A1")),
        ("bot_profile", json!({"app_id":"A1"})),
        ("blocks", json!([{"block_id":"hoot:x"}])),
        ("bot_id", json!("U2")),
        ("type", json!("app_mention")),
        ("subtype", json!("message_changed")),
        ("subtype", json!("channel_join")),
        ("message", json!({"text":"old"})),
        ("edited", json!({"ts":TS})),
        ("hidden", json!(true)),
        ("team", json!("T2")),
        ("channel_type", json!("group")),
        ("channel", json!("D1")),
        ("is_ephemeral", json!(true)),
        ("attachments", json!([])),
        ("ts", json!("not_timestamp")),
    ] {
        let mut payload = alert();
        payload["event"][field] = value;
        assert!(incoming(&payload).is_none(), "{field}");
    }
    for (field, value) in [
        ("team_id", json!("T2")),
        ("is_ext_shared_channel", json!(true)),
        ("event_id", json!("")),
    ] {
        let mut payload = alert();
        payload[field] = value;
        assert!(incoming(&payload).is_none(), "{field}");
    }
}

#[test]
fn reject_edits_private_and_cross_workspace_messages() {
    for (field, value) in [
        ("subtype", json!("message_changed")),
        ("subtype", json!("thread_broadcast")),
        ("message", json!({"user":"U2","text":"<@UHOOT> replay"})),
        ("edited", json!({"ts":TS})),
        ("app_id", json!("A2")),
        ("hidden", json!(true)),
        ("user", json!("USLACKBOT")),
        ("user", json!("UHOOT")),
        ("team", json!("T2")),
        ("user_team", json!("T2")),
        ("channel_type", json!("group")),
        ("is_private", json!(true)),
        ("is_ephemeral", json!(true)),
        ("response_type", json!("ephemeral")),
        ("channel", json!("D1")),
        ("channel", json!("G1")),
        ("ts", json!("not_timestamp")),
    ] {
        let mut payload = human();
        payload["event"]["type"] = json!("message");
        payload["event"][field] = value;
        assert!(incoming(&payload).is_none(), "{field}");
    }
    for (field, value) in [
        ("api_app_id", json!("A2")),
        ("team_id", json!("T2")),
        ("is_ext_shared_channel", json!(true)),
    ] {
        let mut payload = human();
        payload[field] = value;
        assert!(incoming(&payload).is_none(), "{field}");
    }
}

#[test]
fn a_receipt_requires_our_bot_and_round_trips_the_run_id() {
    let id = Uuid::new_v4();
    let valid = echo(id);
    assert!(matches!(incoming(&valid),
        Some(Incoming::Echo {id: run_id,channel,root,ts})
        if run_id == id && channel=="C1" && root==ROOT && ts==TS));
    for (field, value) in [
        ("user", json!("U2")),
        ("app_id", json!("A2")),
        ("bot_id", Value::Null),
        ("subtype", json!("message_changed")),
        ("thread_ts", Value::Null),
    ] {
        let mut invalid = valid.clone();
        invalid["event"][field] = value;
        assert!(incoming(&invalid).is_none());
    }
}

#[test]
fn reply_mentions_only_the_requester_and_does_not_broadcast() {
    let untrusted = format!("{}<!channel> <@U3>", "🦉".repeat(3000));
    let body = reply(
        Uuid::new_v4(),
        "U2",
        "C1",
        ROOT,
        &untrusted,
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    assert_eq!(body["channel"], "C1");
    assert_eq!(body["thread_ts"], ROOT);
    assert_eq!(body["reply_broadcast"], false);
    assert!(!body.to_string().contains("<@"));
    let tagged = reply(
        Uuid::new_v4(),
        "U2",
        "C1",
        ROOT,
        "@requester Please check this.",
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    assert_eq!(tagged["blocks"][0]["text"]["text"], "<@U2>");
    assert_eq!(tagged["blocks"][1]["text"]["text"], "Please check this.");
    assert_eq!(
        body["blocks"][1]["text"]["text"],
        "&lt;!channel&gt; &lt;@U3&gt;"
    );
    assert_eq!(body["blocks"][0]["expand"], true);
    assert_eq!(body["blocks"][1]["expand"], true);
    assert_eq!(body["blocks"][1]["text"]["type"], "mrkdwn");
    assert!(
        reply(
            Uuid::new_v4(),
            "U2><!channel",
            "C1",
            ROOT,
            "x",
            &source(),
            "https://hoot.example"
        )
        .is_none()
    );
}

#[test]
fn setup_and_confirmed_action_links_remain_clickable() {
    let text = "Open <https://hoot.example> or <https://linear.app/acme/issue/PAS-42>.";
    let body = reply(
        Uuid::new_v4(),
        "U2",
        "C1",
        ROOT,
        text,
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    assert_eq!(
        body["blocks"][0]["text"]["text"],
        "Open <https://hoot.example|Hoot Apps> or <https://linear.app/acme/issue/PAS-42|Linear PAS-42>."
    );
}

#[test]
fn ambiguous_responses_never_permit_a_second_post() {
    let ok = json!({"ok":true,"channel":"C1","ts":TS});
    assert!(matches!(delivery(StatusCode::OK,&ok,"C1"),Delivery::Sent(ts) if ts==TS));
    assert!(matches!(
        delivery(StatusCode::OK, &ok, "C2"),
        Delivery::Uncertain
    ));
    assert!(matches!(
        delivery(StatusCode::BAD_GATEWAY, &ok, "C1"),
        Delivery::Uncertain
    ));
    assert!(matches!(
        delivery(
            StatusCode::OK,
            &json!({"ok":false,"error":"internal_error"}),
            "C1"
        ),
        Delivery::Uncertain
    ));
    assert!(matches!(
        delivery(
            StatusCode::OK,
            &json!({"ok":false,"error":"not_in_channel"}),
            "C1"
        ),
        Delivery::Rejected
    ));
    assert!(matches!(
        delivery(StatusCode::TOO_MANY_REQUESTS, &Value::Null, "C1"),
        Delivery::Retry
    ));
}

#[test]
fn require_live_local_humans_and_verified_administrator_flags() {
    let user = json!({"id":"U2","team_id":"T1","is_owner":true,"is_bot":false,"deleted":false,
        "is_restricted":false,"is_ultra_restricted":false,"profile":{"display_name":"Lee"}});
    let owner = parse_member(&user, "T1", "U2").unwrap();
    assert!(owner.admin && owner.eligible);
    let mut primary = user.clone();
    primary["is_owner"] = json!(false);
    primary["is_primary_owner"] = json!(true);
    assert!(parse_member(&primary, "T1", "U2").unwrap().admin);
    assert_eq!(owner.name, "Lee");
    assert!(parse_member(&user, "T2", "U2").is_err());
    assert!(parse_member(&user, "T1", "U3").is_err());
    for flag in [
        "is_bot",
        "is_restricted",
        "is_ultra_restricted",
        "deleted",
        "is_stranger",
        "is_app_user",
    ] {
        let mut bad = user.clone();
        bad[flag] = json!(true);
        let member = parse_member(&bad, "T1", "U2").unwrap();
        assert!(!member.admin && !member.eligible, "{flag}");
    }
}

#[test]
fn only_internal_public_channels_joined_by_the_bot_are_eligible() {
    let channel = json!({"id":"C1","name":"ops","is_channel":true,"is_member":true,"is_archived":false,
        "is_private":false,"is_shared":false,"is_ext_shared":false,"is_org_shared":false});
    assert!(parse_channel(&channel, "T1").is_some());
    for (field, value) in [
        ("is_member", json!(false)),
        ("is_archived", json!(true)),
        ("is_private", json!(true)),
        ("is_shared", json!(true)),
        ("is_ext_shared", json!(true)),
        ("is_org_shared", json!(true)),
        ("is_ext_shared", Value::Null),
        ("context_team_id", json!("T2")),
        ("shared_team_ids", json!(["T1", "T2"])),
        ("is_pending_ext_shared", json!(true)),
    ] {
        let mut invalid = channel.clone();
        invalid[field] = value;
        assert!(parse_channel(&invalid, "T1").is_none(), "{field}");
    }
}

#[test]
fn require_slack_tls_socket_origin() {
    assert!(slack_url("wss://wss-primary.slack.com/link?ticket=test"));
    for url in [
        "ws://wss.slack.com/",
        "wss://slack.com.example.org/",
        "wss://host@foo.slack.com/",
        "wss://fakeslack.com/",
    ] {
        assert!(!slack_url(url));
    }
}

#[tokio::test]
async fn socket_probe_binds_the_app_and_closes_without_acknowledging_events() -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{Message, protocol::Role},
    };
    for (first, expected) in [
        (
            json!({"type":"hello","connection_info":{"app_id":"A1"}}),
            true,
        ),
        (
            json!({"type":"hello","connection_info":{"app_id":"A2"}}),
            false,
        ),
        (json!({"type":"hello"}), false),
        (
            json!({"type":"events_api","envelope_id":"no-ack","payload":human()}),
            false,
        ),
    ] {
        let (client, server) = tokio::io::duplex(8192);
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        server.send(Message::text(first.to_string())).await?;
        assert_eq!(ingress::probe(client, "A1").await.is_ok(), expected);
        assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn socket_ack_follows_commit_and_replayed_edit_creates_no_work(
    db: sqlx::PgPool,
) -> Result<()> {
    use crate::{fixtures, queue};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{Message, protocol::Role},
    };
    let app = fixtures::app(db).await;
    sqlx::query("UPDATE workspace SET active=true,channel='C1',linear_scope='workspace',linear_key_revision=1,model='test/model'")
        .execute(&app.db).await?;
    crate::settings::fixture_connection(&app, "linear").await?;
    fixtures::activate_channel(&app).await;
    let (client, server) = tokio::io::duplex(16384);
    let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let copy = app.clone();
    let worker = tokio::spawn(async move { ingress::session(&copy, client).await });
    server
        .send(Message::text(
            json!({"type":"hello","connection_info":{"app_id":"A1"}}).to_string(),
        ))
        .await?;
    async fn emit(
        server: &mut WebSocketStream<tokio::io::DuplexStream>,
        data: Value,
    ) -> Result<()> {
        let envelope_id = Uuid::new_v4().to_string();
        let envelope = json!({"type":"events_api","envelope_id":envelope_id,"payload":data});
        server.send(Message::text(envelope.to_string())).await?;
        let ack = tokio::time::timeout(Duration::from_secs(3), server.next())
            .await?
            .unwrap()?;
        assert_eq!(
            ack.to_text()?,
            json!({"envelope_id":envelope_id}).to_string()
        );
        Ok(())
    }
    emit(&mut server, human()).await?;
    let read = queue::claim(&app).await?.unwrap();
    assert_eq!(read.text, "checkout status");
    emit(&mut server, human()).await?;
    let mut overlap = human();
    overlap["event_id"] = json!("Ev03");
    overlap["event"]["type"] = json!("message");
    emit(&mut server, overlap.clone()).await?;
    queue::complete(&app, &read, "all clear").await?;
    let post = queue::claim(&app).await?.unwrap();
    assert!(queue::mark_sending(&app, &post).await?);
    // Simulate losing the HTTP response. The independent Slack event
    // confirms delivery without opening up a second post.
    emit(&mut server, echo(post.id)).await?;
    overlap["event_id"] = json!("Ev04");
    overlap["event"]["subtype"] = json!("message_changed");
    overlap["event"]["ts"] = json!("1731234730.000000");
    overlap["event"]["message"] = human()["event"].clone();
    emit(&mut server, overlap).await?;
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT stage,reply_ts FROM queue_runs")
        .fetch_all(&app.db)
        .await?;
    assert_eq!(rows, vec![("sent".into(), TS.into())]);
    // Storage failure must close the stream before a positive receipt.
    app.db.close().await;
    let pending = json!({"type":"events_api","envelope_id":"retry","payload":human()});
    server.send(Message::text(pending.to_string())).await?;
    assert!(
        tokio::time::timeout(Duration::from_secs(3), worker)
            .await??
            .is_err()
    );
    assert!(!matches!(server.next().await, Some(Ok(Message::Text(_)))));
    Ok(())
}

#[test]
fn a_bot_from_another_installation_is_rejected() {
    let mut bot = json!({"id":"B1","user_id":"UHOOT","app_id":"A1","deleted":false});
    assert!(installed_bot(&bot, "B1", "UHOOT", "A1"));
    assert!(!installed_bot(&bot, "B1", "UHOOT", "A2"));
    assert!(!installed_bot(&bot, "B2", "UHOOT", "A1"));
    assert!(!installed_bot(&bot, "B1", "UOTHER", "A1"));
    bot["deleted"] = json!(true);
    assert!(!installed_bot(&bot, "B1", "UHOOT", "A1"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn web_api_verifies_paginated_membership_for_bot_and_actor(db: sqlx::PgPool) -> Result<()> {
    use axum::{
        Json, Router,
        extract::Query,
        http::{HeaderMap, Method, Uri},
    };
    use std::collections::HashMap;
    async fn slack(
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        Query(params): Query<HashMap<String, String>>,
    ) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer bot-test");
        let body = match (method, uri.path()) {
            (Method::POST, "/auth.test") => {
                json!({"ok":true,"team_id":"T1","user_id":"UHOOT","bot_id":"B1"})
            }
            (Method::GET, "/bots.info") => {
                json!({"ok":true,"bot":{"id":params["bot"],"user_id":"UHOOT","app_id":"A1","deleted":false}})
            }
            (Method::GET, "/conversations.history") => {
                assert_eq!(params["channel"], "C1");
                json!({"ok":true,"messages":[
                 {"type":"message","user":"U2","ts":"100.000001","text":"Checkout timeout"},
                 {"type":"message","user":"U2","ts":"100.000002","text":"checkout private","edited":{}},
                 {"type":"message","user":"U2","ts":"100.000003","text":"other"},
                 {"type":"message","user":"UHOOT","ts":"100.000004","text":"checkout bot"},
                 {"type":"message","user":"UHOOT","bot_id":"B1","app_id":"A1","ts":"100.000005","text":"checkout bot"},
                 {"type":"message","subtype":"bot_message","bot_id":"B2","ts":"100.000006","text":"",
                  "attachments":[{"title":"Checkout alert"}]}
                ]})
            }
            // Real conversations.info responses can omit is_member.
            (Method::GET, "/conversations.info") => json!({"ok":true,"channel":{
                "id":params["channel"],"name":"ops","is_channel":true,"is_private":false,"is_archived":false,
                "is_shared":false,"is_org_shared":false,"is_ext_shared":false}}),
            (Method::GET, "/conversations.members") => {
                if params["channel"] == "C2" {
                    json!({"ok":true,"members":["U2"]})
                } else if let Some(cursor) = params.get("cursor") {
                    assert_eq!(cursor, "second==");
                    json!({"ok":true,"members":["UHOOT"]})
                } else {
                    json!({"ok":true,"members":["U2"],"response_metadata":{"next_cursor":"second=="}})
                }
            }
            _ => json!({"ok":false,"error":"example private error body"}),
        };
        Json(body)
    }

    async fn reaction(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer bot-test");
        assert_eq!(body["name"], "owl");
        assert_eq!(body["channel"], "C1");
        Json(match body["timestamp"].as_str() {
            Some(TS) => json!({"ok":true}),
            Some(ROOT) => json!({"ok":false,"error":"already_reacted"}),
            _ => json!({"ok":false,"error":"missing_scope"}),
        })
    }
    let app = crate::fixtures::app(db).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(reqwest::Client::builder().no_proxy().build()?, app.config);
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/reactions.add", axum::routing::post(reaction))
                .fallback(slack),
        )
        .await
    });
    client.verify().await?;
    assert!(client.add_owl("C1", TS).await?);
    assert!(!client.add_owl("C1", ROOT).await?);
    assert!(client.add_owl("C1", "100.000003").await.is_err());
    let hits = client.recent("C1", "checkout").await?;
    assert_eq!(
        hits,
        json!([{"user":"U2","ts":"100.000001","text":"Checkout timeout"},
            {"app":"B2","ts":"100.000006","text":"Checkout alert"}])
    );
    assert_eq!(client.recent("C1", "").await?.as_array().unwrap().len(), 3);
    assert_eq!(client.channel("C1", Some("U2")).await?.name, "ops");
    assert!(client.channel("C1", Some("U3")).await.is_err());
    assert!(client.channel("C2", Some("U2")).await.is_err());
    assert!(client.channel("C2", None).await.is_err());
    let error = client.member("U1").await.unwrap_err().to_string();
    assert!(!error.contains("example private"));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn an_emoji_and_a_file_go_to_the_thread_of_the_job() -> Result<()> {
    use axum::{Json, Router, body::Bytes, extract::State, http::Uri};
    type Log = Arc<std::sync::Mutex<Vec<Value>>>;
    async fn slack(State((base, log)): State<(String, Log)>, uri: Uri, body: Bytes) -> Json<Value> {
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Json(match uri.path() {
            "/reactions.add" => {
                assert_eq!(
                    (&body["channel"], &body["timestamp"]),
                    (&json!("C1"), &json!(TS))
                );
                match body["name"].as_str().unwrap() {
                    "tada" => json!({"ok":true}),
                    "eyes" => json!({"ok":false,"error":"already_reacted"}),
                    "nope" => json!({"ok":false,"error":"invalid_name"}),
                    _ => json!({"ok":false,"error":"missing_scope"}),
                }
            }
            "/files.getUploadURLExternal" => {
                json!({"ok":true,"upload_url":format!("{base}/upload/v1/ticket"),"file_id":"F0CSV"})
            }
            "/files.completeUploadExternal" => {
                log.lock().unwrap().push(body);
                json!({"ok":true,"files":[{"id":"F0CSV"}]})
            }
            _ => json!({}),
        })
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let log = Log::default();
    let router = Router::new()
        .fallback(slack)
        .with_state((base.clone(), log.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(base);
    let mut job = crate::fixtures::job(ROOT);
    assert!(client.react(&job, TS, "tada").await.is_ok());
    assert!(client.react(&job, TS, "eyes").await.is_ok());
    assert!(
        client
            .react(&job, TS, "nope")
            .await
            .unwrap_err()
            .contains("no emoji")
    );
    assert!(client.react(&job, TS, "warning").await.is_err());
    assert!(client.react(&job, "not a time", "tada").await.is_err());
    let ticket = client.stage_file("a.csv", b"id".to_vec()).await.unwrap();
    client
        .share_file((&job).into(), "a.csv", &ticket)
        .await
        .unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        [json!({"files":[{"id":"F0CSV","title":"a.csv"}],"channel_id":"C1","thread_ts":ROOT})]
    );
    job.team_id = "T9".into();
    assert!(client.react(&job, TS, "tada").await.is_err());
    assert!(
        client
            .share_file((&job).into(), "a.csv", &ticket)
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}

#[test]
fn proposal_buttons_use_the_stored_action_and_id() {
    let id = Uuid::new_v4();
    let mut body = reply(
        id,
        "U2",
        "C1",
        ROOT,
        "Proposed action",
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    assert_eq!(body["blocks"].as_array().unwrap().len(), 1);
    add_controls(
        &mut body,
        id,
        &json!({"action":{"Create":{"title":"untrusted"}}}),
    );
    let actions = &body["blocks"][1];
    assert_eq!(actions["block_id"], format!("proposal:{id}"));
    assert_eq!(actions["elements"][0]["text"]["text"], "Create issue");
    assert_eq!(actions["elements"][0]["value"], id.to_string());
    assert_eq!(actions["elements"][1]["action_id"], "hoot_cancel");
    assert!(!actions.to_string().contains("untrusted"));
}

#[test]
fn markdown_investigation_and_verified_inline_link() {
    let text = "**PR #10** merged on Nov 26.\n\n## What changed\n\n1. `tools/build.mjs` rejects symlinks.\n2. `tests/cli.rs` covers FIFOs.\n\n- Discussed in <https://slack.com/archives/C123ABC/p1700000000123456>.\n- Fixes PAS-2535 in <https://github.com/pmdroid/rulecheck/pull/10>.";
    let body = reply(
        Uuid::new_v4(),
        "U2",
        "C1",
        ROOT,
        text,
        &source(),
        "https://hoot.example",
    )
    .unwrap();
    let section = &body["blocks"][0]["text"];
    assert_eq!(section["verbatim"], true);
    assert_eq!(
        section["text"],
        "*PR #10* merged on Nov 26.\n\n*What changed*\n1. `tools/build.mjs` rejects symlinks.\n2. `tests/cli.rs` covers FIFOs.\n\n• Discussed in <https://slack.com/archives/C123ABC/p1700000000123456|Slack message>.\n• Fixes PAS-2535 in <https://github.com/pmdroid/rulecheck/pull/10|pmdroid/rulecheck#10>."
    );
    assert_eq!(body["blocks"].as_array().unwrap().len(), 1);
    assert_eq!(body["unfurl_links"], false);
    assert_eq!(body["unfurl_media"], false);
    assert!(markdown::citation("https://github.com/org/repo|fake>").is_none());
    let registry = crate::broker::tests::registry(crate::broker::tests::FIXTURE_APPROVAL);
    assert!(
        registry
            .citation("https://api.fixture.example/v1/projects/p1/items")
            .is_some()
    );
    assert!(
        registry
            .citation("https://api.fixture.example.example.org/v1/projects/p1/items")
            .is_none()
    );
    assert!(markdown::citation("https://linear.app/acme/issue/PAS-2535").is_some());
    let unsafe_text = markdown::sections(
        "[click](https://example.org) &#60;!here&#62; <@U1> &",
        Some((&source(), "https://hoot.example")),
    );
    assert_eq!(unsafe_text, ["click &lt;!here&gt; &lt;@U1&gt; &amp;"]);
    let code = markdown::sections(&format!("```rs\n{}\n```", "🦉".repeat(8000)), None);
    assert!(
        code.iter()
            .all(|s| s.chars().count() <= 3000 && s.starts_with("```") && s.ends_with("```"))
    );
    assert_eq!(code.concat().matches('🦉').count(), 8000);
}

// Every reply attempt names its outcome and Slack's error code inside the run
// span, and never the reply text, the token or Slack's response body.
#[tokio::test]
async fn reply_attempts_log_outcomes_and_codes_without_content() -> Result<()> {
    use crate::telemetry::capture::Capture;
    use axum::{Json, Router, http::StatusCode as Status, response::IntoResponse};
    use tracing::Instrument;
    async fn post(Json(body): Json<Value>) -> axum::response::Response {
        let ok = json!({"ok":true,"channel":"C1","ts":TS});
        match body["thread_ts"].as_str() {
            Some("100.000001") => Json(ok).into_response(),
            Some("100.000002") => {
                let mut truncated = ok;
                truncated["response_metadata"] = json!({"warnings":["message_truncated"]});
                Json(truncated).into_response()
            }
            Some("100.000003") => Json(json!({"ok":false,"error":"ratelimited"})).into_response(),
            Some("100.000004") => {
                Json(json!({"ok":false,"error":"invalid_blocks","detail":"private-slack-body"}))
                    .into_response()
            }
            Some("100.000005") => {
                Json(json!({"ok":false,"error":"Bearer private-slack-body"})).into_response()
            }
            _ => (Status::INTERNAL_SERVER_ERROR, "private-slack-body").into_response(),
        }
    }
    let (log, _guard) = Capture::start();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new().route("/chat.postMessage", axum::routing::post(post));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut ids = Vec::new();
    let mut outcomes = Vec::new();
    for n in 1..=6 {
        let job = crate::fixtures::job(&format!("100.00000{n}"));
        ids.push(job.id.to_string());
        let delivery = client
            .post(&job, "private-answer")
            .instrument(crate::telemetry::run_span(&job))
            .await;
        outcomes.push(delivery);
    }
    let long = crate::fixtures::job(ROOT);
    ids.push(long.id.to_string());
    let rejected = client
        .post(&long, &"x".repeat(12_001))
        .instrument(crate::telemetry::run_span(&long))
        .await;
    server.abort();

    assert!(matches!(outcomes[0], Delivery::Sent(_)));
    assert!(matches!(outcomes[1], Delivery::Sent(_)));
    assert!(matches!(outcomes[2], Delivery::Retry));
    assert!(matches!(outcomes[3], Delivery::Rejected));
    assert!(matches!(outcomes[4], Delivery::Uncertain));
    assert!(matches!(outcomes[5], Delivery::Uncertain));
    assert!(matches!(rejected, Delivery::Rejected));
    log.assert_safe(&["private-", "bot-test", "socket-test", "xxxxxxxx"]);
    let replies = log.named("slack.reply");
    assert_eq!(replies.len(), 7);
    let field = |i: usize, k: &str| replies[i].get(k).cloned().unwrap_or_default();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(&field(i, "span.run_id"), id);
        assert_eq!(field(i, "span.stage"), "send");
    }
    let expected = [
        ("sent", "ok", "", "INFO"),
        ("sent", "truncated", "", "WARN"),
        ("retry", "rate_limited", "ratelimited", "WARN"),
        ("rejected", "slack_error", "invalid_blocks", "WARN"),
        ("uncertain", "unexpected_response", "", "WARN"),
        ("uncertain", "http_status", "", "WARN"),
        ("rejected", "reply_too_long", "", "WARN"),
    ];
    for (i, (outcome, reason, code, level)) in expected.into_iter().enumerate() {
        assert_eq!(
            (
                field(i, "outcome"),
                field(i, "reason"),
                field(i, "code"),
                field(i, "level")
            ),
            (outcome.into(), reason.into(), code.into(), level.into()),
            "attempt {i}"
        );
    }
    assert_eq!(field(1, "truncated"), "true");
    assert_eq!(field(5, "status"), "500");
    Ok(())
}

fn visual(file: &str, handle: &str) -> VisualPost {
    VisualPost {
        file_id: file.into(),
        handle: handle.into(),
        title: "Rulecheck pipeline".into(),
        caption: "Here is the Rulecheck pipeline.".into(),
        alt_text:
            "Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report."
                .into(),
        version: 1,
        generated: false,
    }
}

#[test]
fn a_generated_image_posts_with_regenerate_alone() {
    let handle = "q8U3Sd7Yb0xk1lZ2aV9mHcR4tW6pNe5J";
    let post = VisualPost {
        title: "Generated image".into(),
        caption: "Here is the owl.".into(),
        alt_text: "An owl carrying a letter".into(),
        version: 2,
        generated: true,
        ..visual("F0IMAGE", handle)
    };
    let body = visual_message(Uuid::nil(), "U2", "C1", ROOT, &post).unwrap();
    assert_eq!(body["text"], "Generated image (version 2)");
    assert_eq!(
        body["blocks"][1],
        json!({"type":"image","slack_file":{"id":"F0IMAGE"},"alt_text":"An owl carrying a letter",
            "title":{"type":"plain_text","text":"Generated image"}})
    );
    // No HTML exists to download, and the cost of a new picture is stated.
    assert_eq!(
        body["blocks"][2]["elements"][0]["text"],
        "Version 2 · Generated image · Regenerate makes a new paid request"
    );
    assert_eq!(
        body["blocks"][3]["elements"],
        json!([{"type":"button","action_id":"hoot_visual_regenerate","value":handle,
            "text":{"type":"plain_text","text":"Regenerate"}}])
    );
    // A post stored before images existed is a mockup.
    let old: VisualPost = serde_json::from_value(json!({"file_id":"F1","handle":handle,
        "title":"t","caption":"c","alt_text":"a","version":1}))
    .unwrap();
    assert!(!old.generated);
}

#[test]
fn visual_message_posts_image_caption_alt_text_and_two_buttons_only() {
    let id = Uuid::nil();
    let handle = "q8U3Sd7Yb0xk1lZ2aV9mHcR4tW6pNe5J";
    let body = visual_message(id, "U2", "C1", ROOT, &visual("F0VISUAL", handle)).unwrap();
    assert_eq!(
        body,
        json!({
            "channel":"C1","thread_ts":ROOT,"text":"Rulecheck pipeline (version 1)",
            "blocks":[
                {"type":"section","block_id":format!("hoot:{id}"),
                 "text":{"type":"mrkdwn","verbatim":true,"text":"Here is the Rulecheck pipeline."}},
                {"type":"image","slack_file":{"id":"F0VISUAL"},
                 "alt_text":"Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report.",
                 "title":{"type":"plain_text","text":"Rulecheck pipeline"}},
                {"type":"context","elements":[{"type":"plain_text","text":"Version 1 · PNG rendered from static HTML"}]},
                {"type":"actions","block_id":"hoot_visual","elements":[
                    {"type":"button","action_id":"hoot_visual_download","value":handle,
                     "text":{"type":"plain_text","text":"Download HTML"}},
                    {"type":"button","action_id":"hoot_visual_regenerate","value":handle,
                     "text":{"type":"plain_text","text":"Regenerate"}}
                ]}
            ],
            "unfurl_links":false,"unfurl_media":false,"reply_broadcast":false
        })
    );
    // The echo of this post is a receipt for the same run.
    let mut payload = human();
    let mut event = body.clone();
    event.as_object_mut().unwrap().extend(
        json!({"type":"message","ts":TS,"user":"UHOOT","app_id":"A1","bot_id":"B1"})
            .as_object()
            .unwrap()
            .clone(),
    );
    payload["event"] = event;
    assert!(matches!(incoming(&payload), Some(Incoming::Echo { id: echoed, .. }) if echoed == id));
    // Markup, links and bad identifiers never become a post.
    for broken in [
        VisualPost {
            caption: "<main><h1>Rulecheck</h1></main>".into(),
            ..visual("F0VISUAL", handle)
        },
        VisualPost {
            alt_text: "see https://example.org".into(),
            ..visual("F0VISUAL", handle)
        },
        VisualPost {
            title: "x\u{7}".into(),
            ..visual("F0VISUAL", handle)
        },
        visual("https://files.slack.com/x", handle),
        visual("F0VISUAL", "not-a-handle"),
        VisualPost {
            version: 0,
            ..visual("F0VISUAL", handle)
        },
    ] {
        assert!(visual_message(id, "U2", "C1", ROOT, &broken).is_none());
    }
    assert!(visual_message(id, "U2", "C1", "not-a-ts", &visual("F0VISUAL", handle)).is_none());
}

#[tokio::test]
async fn working_indicator_falls_back_only_when_native_status_is_unavailable() -> Result<()> {
    use axum::{Json, Router, extract::State, http::Uri};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Mock {
        response: Value,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
    }

    async fn slack(State(mock): State<Mock>, uri: Uri, Json(body): Json<Value>) -> Json<Value> {
        mock.calls
            .lock()
            .unwrap()
            .push((uri.path().to_owned(), body));
        Json(if uri.path() == "/agents.sessions.setStatus" {
            mock.response
        } else {
            json!({"ok": true})
        })
    }

    for (response, fallback, succeeds) in [
        (json!({"ok":false,"error":"method_deprecated"}), true, true),
        (json!({"ok":false,"error":"feature_disabled"}), true, true),
        (json!({"ok":false,"error":"missing_scope"}), true, true),
        (
            json!({"ok":true,"warning":"missing_agent_session_stopped_event_subscription"}),
            false,
            true,
        ),
        (json!({"ok":false,"error":"no_permission"}), false, false),
        (json!({"ok":false,"error":"fatal_error"}), false, false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let calls = Arc::new(Mutex::new(vec![]));
        let mock = Mock {
            response: response.clone(),
            calls: calls.clone(),
        };
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(slack).with_state(mock)).await
        });
        let mut client = new(
            reqwest::Client::builder().no_proxy().build()?,
            Arc::new(crate::fixtures::config()),
        );
        client.test_api = Some(base);
        let job = crate::fixtures::job(ROOT);
        for (label, state) in [("is working…", "processing"), ("", "active")] {
            assert_eq!(
                client.working(&job, label).await.is_ok(),
                succeeds,
                "{response}"
            );
            let mut observed = calls.lock().unwrap();
            assert_eq!(
                observed[0],
                (
                    "/agents.sessions.setStatus".to_owned(),
                    json!({"channel_id": job.channel, "thread_ts": ROOT, "status": state, "initiator_user_id": job.actor})
                )
            );
            if fallback {
                assert_eq!(
                    observed[1],
                    (
                        "/assistant.threads.setStatus".to_owned(),
                        json!({"channel_id": job.channel, "thread_ts": ROOT, "status": label})
                    )
                );
            }
            assert_eq!(observed.len(), if fallback { 2 } else { 1 }, "{response}");
            observed.clear();
        }
        server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn working_indicator_uses_and_clears_a_content_free_reaction_on_missing_scope() -> Result<()>
{
    use axum::{Json, Router, extract::State, http::Uri};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    };

    #[derive(Default)]
    struct Mock {
        mode: AtomicU8,
        calls: Mutex<Vec<(String, Value)>>,
    }
    async fn slack(
        State(mock): State<Arc<Mock>>,
        uri: Uri,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        mock.calls
            .lock()
            .unwrap()
            .push((uri.path().to_owned(), body));
        Json(match (uri.path(), mock.mode.load(Ordering::Relaxed)) {
            ("/agents.sessions.setStatus", 2) => json!({"ok":true}),
            ("/assistant.threads.setStatus", 1) => json!({"ok":false,"error":"not_in_channel"}),
            ("/agents.sessions.setStatus" | "/assistant.threads.setStatus", _) => {
                json!({"ok":false,"error":"missing_scope"})
            }
            ("/reactions.add", _) => json!({"ok":false,"error":"already_reacted"}),
            ("/reactions.remove", _) => json!({"ok":false,"error":"no_reaction"}),
            _ => unreachable!(),
        })
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let mock = Arc::new(Mock::default());
    let route = Router::new().fallback(slack).with_state(mock.clone());
    let server = tokio::spawn(async move { axum::serve(listener, route).await });
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(base);
    let job = crate::fixtures::job(ROOT);
    assert!(!client.working_scope_missing());
    client.working(&job, "is reading private material…").await?;
    assert!(client.working_scope_missing());
    client.agent_status(&job, "suspended").await?;
    client.working(&job, "").await?;
    {
        let calls = mock.calls.lock().unwrap();
        let reactions: Vec<_> = calls
            .iter()
            .filter(|(path, _)| path.starts_with("/reactions."))
            .collect();
        assert_eq!(reactions.len(), 3);
        assert_eq!(reactions[0].0, "/reactions.add");
        assert_eq!(reactions[1].0, "/reactions.remove");
        assert_eq!(reactions[2].0, "/reactions.remove");
        for (_, body) in reactions {
            assert_eq!(
                *body,
                json!({"channel":job.channel,"timestamp":ROOT,"name":"eyes"})
            );
        }
    }

    mock.mode.store(1, Ordering::Relaxed);
    mock.calls.lock().unwrap().clear();
    assert!(client.working(&job, "is working…").await.is_err());
    assert_eq!(mock.calls.lock().unwrap().len(), 2);

    mock.mode.store(2, Ordering::Relaxed);
    mock.calls.lock().unwrap().clear();
    client.agent_status(&job, "active").await?;
    assert!(!client.working_scope_missing());
    assert_eq!(mock.calls.lock().unwrap()[1].0, "/reactions.remove");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn web_api_uploads_privately_posts_inline_and_downloads_by_direct_message() -> Result<()> {
    use axum::{Json, Router, body::Bytes, extract::State, http::Uri};
    use std::sync::{Arc, Mutex};
    type Log = Arc<Mutex<Vec<(String, Value)>>>;
    #[derive(Clone)]
    struct Mock {
        base: String,
        log: Log,
    }
    async fn slack(State(m): State<Mock>, uri: Uri, body: Bytes) -> Json<Value> {
        let path = uri.path().to_owned();
        let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| {
            if path.starts_with("/upload/") {
                json!({"bytes":body.len(),"png":body.starts_with(b"\x89PNG")})
            } else {
                json!(String::from_utf8_lossy(&body))
            }
        });
        m.log.lock().unwrap().push((path.clone(), parsed.clone()));
        Json(match path.as_str() {
            "/files.getUploadURLExternal" if parsed.as_str().unwrap().contains("noscope") => {
                json!({"ok":false,"error":"missing_scope","needed":"files:write"})
            }
            "/files.getUploadURLExternal" => {
                json!({"ok":true,"upload_url":format!("{}/upload/v1/ticket",m.base),"file_id":"F0VISUAL"})
            }
            p if p.starts_with("/upload/") => json!({}),
            "/files.completeUploadExternal" => json!({"ok":true,"files":[{"id":"F0VISUAL"}]}),
            "/conversations.open" => json!({"ok":true,"channel":{"id":"D0DIRECT"}}),
            "/chat.postMessage" if parsed["blocks"][1]["slack_file"]["id"] == "F0PENDING" => {
                json!({"ok":false,"error":"invalid_blocks"})
            }
            "/chat.postMessage" => json!({"ok":true,"channel":"C1","ts":TS}),
            "/chat.postEphemeral" => json!({"ok":true}),
            _ => json!({"ok":false,"error":"unknown_method"}),
        })
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let log: Log = Arc::default();
    let mock = Mock {
        base: base.clone(),
        log: log.clone(),
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(slack).with_state(mock)).await
    });
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(base);
    let job = crate::visuals::tests::job("Draw the Rulecheck pipeline", true, ROOT);
    let job = Job {
        root: ROOT.into(),
        actor: "U2".into(),
        ..job
    };
    let png = b"\x89PNG\r\n\x1a\nfixture".to_vec();
    let handle = crate::visuals::handle();

    // 1. Private upload (no channel) and one threaded post with the image.
    let file = client
        .upload_private("visual-v1.png", "Rulecheck pipeline", png.clone())
        .await
        .unwrap();
    assert_eq!(file, "F0VISUAL");
    let sent = client.post_visual(&job, &visual(&file, &handle)).await;
    assert!(matches!(sent, Delivery::Sent(ts) if ts == TS));
    // 2. A file Slack is still processing is retried, never rejected.
    let pending = client
        .post_visual(&job, &visual("F0PENDING", &handle))
        .await;
    assert!(matches!(pending, Delivery::Retry));
    // 3. Download HTML goes to the requester's direct message only.
    client
        .send_private("U2", "visual-v1.html", b"<!doctype html>".to_vec())
        .await
        .unwrap();
    // 4. Missing files:write is reported as such, without the Slack body.
    assert_eq!(
        client.upload_private("noscope.png", "t", png).await,
        Err(FileError::MissingScope)
    );
    client
        .ephemeral(
            "C1",
            "U2",
            Some(ROOT),
            "Only the person who asked can use these buttons.",
        )
        .await?;
    server.abort();

    let log = log.lock().unwrap().clone();
    let calls: Vec<_> = log.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        calls,
        [
            "/files.getUploadURLExternal",
            "/upload/v1/ticket",
            "/files.completeUploadExternal",
            "/chat.postMessage",
            "/chat.postMessage",
            "/conversations.open",
            "/files.getUploadURLExternal",
            "/upload/v1/ticket",
            "/files.completeUploadExternal",
            "/files.getUploadURLExternal",
            "/chat.postEphemeral",
        ]
    );
    // The PNG upload is never shared to a channel by itself.
    assert_eq!(
        log[2].1,
        json!({"files":[{"id":"F0VISUAL","title":"Rulecheck pipeline"}]})
    );
    assert_eq!(log[1].1, json!({"bytes":15,"png":true}));
    assert_eq!(log[3].1["thread_ts"], ROOT);
    assert_eq!(log[3].1["blocks"][1]["slack_file"]["id"], "F0VISUAL");
    assert_eq!(log[5].1, json!({"users":"U2"}));
    assert_eq!(
        log[8].1,
        json!({"files":[{"id":"F0VISUAL","title":"visual-v1.html"}],"channel_id":"D0DIRECT"})
    );
    assert_eq!(
        log[10].1,
        json!({"channel":"C1","user":"U2","thread_ts":ROOT,"unfurl_links":false,"unfurl_media":false,"text":"Only the person who asked can use these buttons."})
    );
    // No request to a public channel carries markup.
    for (path, body) in &log {
        if path.starts_with("/chat.") {
            assert!(!crate::artifacts::has_markup(&body.to_string()), "{path}");
        }
    }
    if std::env::var_os("HOOT_SLACK_EVIDENCE").is_some() {
        for (path, body) in &log {
            println!("{path} {body}");
        }
    }
    Ok(())
}

#[test]
fn multipart_keeps_links_whole_and_balances_unicode_code() {
    let mut job = crate::fixtures::job(ROOT);
    let dashboard = "https://hoot.example";
    assert!(multipart(&job, "Short answer", dashboard).is_none());
    let link = "https://linear.app/acme/issue/PAS-42";
    let text = format!(
        "{}<{link}>\n\n```rs\n{}\n```\n\nConclusion",
        "a".repeat(2978),
        "🦉 & <x>\n".repeat(2300)
    );
    assert!(
        !multipart(&job, &text, dashboard)
            .unwrap()
            .concat()
            .contains(&"<@U2>".to_owned())
    );
    let parts = multipart(&job, &format!("@requester {text}"), dashboard).unwrap();
    assert!(parts.len() > 1);
    let mut owls = 0;
    let mut links = 0;
    for (i, sections) in parts.iter().enumerate() {
        let body = part_message(&job, sections).unwrap();
        assert_eq!(body["thread_ts"], ROOT);
        assert_eq!(
            body["blocks"][0]["block_id"],
            format!("hoot:{}", job.part_id.unwrap_or(job.id))
        );
        assert_eq!(body["blocks"][0]["text"]["text"] == "<@U2>", i == 0);
        assert!(body["blocks"].as_array().unwrap().len() <= 5);
        for section in sections {
            assert!(section.chars().count() <= 3000);
            assert_eq!(section.matches("```").count() % 2, 0);
            owls += section.matches('🦉').count();
            links += section.matches(&format!("<{link}|Linear PAS-42>")).count();
        }
        job.part_id = Some(Uuid::new_v4());
    }
    assert_eq!((owls, links), (2300, 1));
    assert!(
        parts
            .last()
            .unwrap()
            .last()
            .unwrap()
            .ends_with("Conclusion")
    );
}

#[tokio::test]
async fn proposal_edits_replace_controls_only_on_the_bound_reply() -> Result<()> {
    use axum::{Json, Router, http::HeaderMap, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new().route(
        "/chat.update",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer bot-test");
            assert_eq!(body["channel"], "C1");
            assert_eq!(body["ts"], TS);
            assert!(body.get("thread_ts").is_none());
            assert!(!body.to_string().contains("evil.example"));
            assert_eq!(body["blocks"][1]["text"]["type"], "plain_text");
            assert_eq!(
                body["text"],
                "✅ Change applied\nApproved by `@U2`\n&lt;!channel&gt; &amp; details"
            );
            Json(json!({"ok":true,"channel":"C1","ts":TS}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let job = crate::fixtures::job(ROOT);
    let outcome = crate::actions::Outcome::Succeeded {
        label: Some("<!everyone>".into()),
        title: Some("<!channel> & details".into()),
        identifier: Some("M-1".into()),
        link: Some("https://evil.example/issue/M-1".into()),
    };
    assert!(proposal_update(&job, ROOT, None, true).is_err());
    let body = proposal_update(&job, TS, Some(&outcome), true)?;
    assert_eq!(client.update(&body).await, EditDelivery::Applied(TS.into()));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn edit_errors_have_safe_causes_and_honor_retry_after() -> Result<()> {
    use axum::{Json, Router, response::IntoResponse, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new().route(
        "/chat.update",
        post(|Json(body): Json<Value>| async move {
            if body["error"] == "limited" {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "75")],
                    "sensitive",
                )
                    .into_response();
            }
            Json(json!({"ok":false,"error":body["error"],"detail":"sensitive"})).into_response()
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    use EditDelivery::*;
    for (error, expected) in [
        ("limited", RetryAfter(75)),
        ("message_not_found", Rejected("target_missing")),
        ("not_in_channel", Rejected("channel_inaccessible")),
        ("token_revoked", Rejected("installation_invalid")),
        ("sensitive", Rejected("slack_rejected")),
    ] {
        assert_eq!(client.update(&json!({"error":error})).await, expected);
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn a_choice_is_private_and_the_waiting_line_is_not() -> Result<()> {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route(
            "/chat.postEphemeral",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(
                    (&body["channel"], &body["user"]),
                    (&json!("C1"), &json!("U2"))
                );
                assert_eq!(body["thread_ts"], ROOT);
                assert!(body.to_string().contains("Select a project"));
                Json(json!({"ok":true,"message_ts":TS}))
            }),
        )
        .route(
            "/chat.postMessage",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["thread_ts"], ROOT);
                Json(json!({"ok":true,"channel":"C1","ts":TS}))
            }),
        )
        .route(
            "/chat.update",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["ts"], TS);
                Json(json!({"ok":true,"channel":"C1","ts":TS}))
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut job = crate::fixtures::job(ROOT);
    let blocks = json!([{"type":"section","text":{"type":"plain_text","text":"Select a project"}}]);
    assert!(matches!(client.choice_prompt(&job, &blocks).await, Delivery::Sent(ts) if ts == TS));
    let line = client.waiting_line(&job, None, "Waiting").await.unwrap();
    assert_eq!(line, TS);
    assert!(
        client
            .waiting_line(&job, Some(&line), "Answered")
            .await
            .is_some()
    );
    job.channel = "D2".into();
    assert!(matches!(
        client.choice_prompt(&job, &blocks).await,
        Delivery::Rejected
    ));
    assert!(client.waiting_line(&job, None, "Waiting").await.is_none());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn approval_and_no_hook_receipt_are_requester_only() -> Result<()> {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new().route(
        "/chat.postEphemeral",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["user"], "U2");
            assert_eq!(body["channel"], "C1");
            assert_eq!(body["thread_ts"], ROOT);
            assert!(body.get("reply_broadcast").is_none() && body.get("ts").is_none());
            if body["text"]
                .as_str()
                .unwrap()
                .starts_with("Proposed action")
            {
                let buttons = body["blocks"].as_array().unwrap().last().unwrap();
                assert_eq!(buttons["elements"][0]["action_id"], "hoot_confirm");
                assert_eq!(buttons["elements"][1]["action_id"], "hoot_cancel");
            } else {
                assert_eq!(
                    body["text"],
                    "Approval expired. Ask again to request a new approval."
                );
            }
            Json(json!({"ok":true,"message_ts":TS}))
        }),
    );
    let router = router.route(
        "/actions/replace",
        post(
            |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
                assert!(!headers.contains_key("authorization"));
                assert_eq!(body["response_type"], "ephemeral");
                assert_eq!(body["replace_original"], true);
                assert!(body.get("channel").is_none());
                assert!(!body.to_string().contains("button"));
                "ok"
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut job = crate::fixtures::job(ROOT);
    job.proposal = Some(json!({"action":{"Plugin":{}}}));
    assert!(
        matches!(client.post(&job,"Proposed action\nprivate action").await,Delivery::Sent(ts) if ts==TS)
    );
    let mut notice = proposal_update(&job, TS, Some(&crate::actions::Outcome::Expired), false)?;
    notice["user"] = json!(job.actor);
    notice["thread_ts"] = json!(job.root);
    assert_eq!(
        client.update_private(&notice, None, false).await,
        EditDelivery::Applied(TS.into())
    );
    let hook = "https://hooks.slack.com/actions/T1/B1/secret";
    assert!(response_hook(hook));
    assert!(client.replace_login(hook, "Signed in, continuing…").await);
    assert!(
        !client
            .replace_login("https://example.org/actions/not-slack", "Cancelled")
            .await
    );
    assert_eq!(
        client.update_private(&notice, Some(hook), true).await,
        EditDelivery::Applied(TS.into())
    );
    for url in [
        "http://hooks.slack.com/actions/T1/B1/secret",
        "https://hooks.slack.com.fake.example/actions/T1/B1/secret",
        "https://hooks.slack.com/services/T1/B1/secret",
        "https://example.org/actions/T1/B1/secret",
    ] {
        assert!(!response_hook(url));
    }
    server.abort();
    Ok(())
}

#[test]
fn only_local_human_ims_can_enter_personal_notes() {
    let mut payload = human();
    payload["event"] = json!({"type":"message","channel":"D1","channel_type":"im","ts":TS,"user":"U2","text":"Remember that I use Gmail"});
    assert!(matches!(incoming(&payload), Some(Incoming::Personal(_))));
    for (field, bad) in [
        ("channel", "C1"),
        ("channel_type", "mpim"),
        ("team", "T2"),
        ("user", "UHOOT"),
        ("subtype", "message_changed"),
        ("bot_id", "B2"),
    ] {
        let mut invalid = payload.clone();
        invalid["event"][field] = json!(bad);
        assert!(incoming(&invalid).is_none());
    }
}

fn http_app(app: &crate::App) -> crate::App {
    let mut copy = app.clone();
    let mut cfg = crate::fixtures::config();
    cfg.transport = crate::config::SlackTransport::Http("test-signing-key".into());
    copy.config = Arc::new(cfg);
    copy
}

async fn signed(
    app: &crate::App,
    payload: &Value,
    offset: i64,
    tamper: bool,
) -> axum::response::Response {
    use tower::ServiceExt;
    let (path, mime, mut body) = if payload["type"] == "block_actions" {
        (
            "/slack/interactions",
            "application/x-www-form-urlencoded",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish(),
        )
    } else {
        ("/slack/events", "application/json", payload.to_string())
    };
    let ts = chrono::Utc::now().timestamp() + offset;
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"test-signing-key");
    let tag = ring::hmac::sign(&key, format!("v0:{ts}:{body}").as_bytes());
    let signature = tag.as_ref().iter().fold(String::from("v0="), |mut s, b| {
        use std::fmt::Write;
        write!(s, "{b:02x}").unwrap();
        s
    });
    if tamper {
        body.push(' ');
    }
    let req = axum::http::Request::post(path)
        .header("content-type", mime)
        .header("x-slack-request-timestamp", ts)
        .header("x-slack-signature", signature)
        .body(axum::body::Body::from(body))
        .unwrap();
    crate::web::router(app.clone()).oneshot(req).await.unwrap()
}

pub(crate) async fn click(app: &crate::App, envelope: &Value) {
    assert_eq!(
        signed(&http_app(app), &envelope["payload"], 0, false)
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn signed_challenge_needs_no_database_or_dashboard_session() {
    let app = crate::fixtures::offline_app();
    let challenge = json!({"type":"url_verification","challenge":"a+b & c"});
    for p in [&challenge, &json!({"type":"block_actions"})] {
        assert_eq!(
            signed(&app, p, 0, false).await.status(),
            StatusCode::NOT_FOUND
        );
    }
    let app = http_app(&app);
    let response = signed(&app, &challenge, 0, false).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 128)
            .await
            .unwrap(),
        "a+b & c"
    );
    assert_eq!(
        signed(&app, &challenge, 0, true).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        signed(&app, &json!({"padding":"x".repeat(1024*1024)}), 0, false)
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn signed_events_commit_once_before_ack(db: sqlx::PgPool) -> Result<()> {
    use crate::{fixtures, queue};
    let providers = Arc::new(fixtures::FakeProviders::default());
    providers
        .slow_chat
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let app = http_app(&fixtures::app_with_providers(db, providers.clone()).await);
    sqlx::query("UPDATE workspace SET active=true,channel='C1',linear_scope='workspace',linear_key_revision=1,model='test/model'")
        .execute(&app.db).await?;
    crate::settings::fixture_connection(&app, "linear").await?;
    fixtures::activate_channel(&app).await;
    let event = human();
    for offset in [-301, 600] {
        assert_eq!(
            signed(&app, &event, offset, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for key in ["team_id", "api_app_id"] {
        let mut wrong = human();
        wrong[key] = json!("OTHER");
        assert_eq!(
            signed(&app, &wrong, 0, false).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let mut dm = human();
    dm["event"] = json!({"type":"message","channel":"D1","channel_type":"im","ts":TS,"user":"U2","text":"Remember that I use Gmail for email"});
    assert_eq!(signed(&app, &dm, 0, false).await.status(), StatusCode::OK);
    let Some(Incoming::Personal(personal)) = incoming(&dm) else {
        panic!()
    };
    assert!(
        crate::notes::direct_message(&app, &personal)
            .await?
            .is_none()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_dm_receipts")
            .fetch_one(&app.db)
            .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM queue_runs")
            .fetch_one(&app.db)
            .await?,
        0
    );
    let mut lock = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM workspace WHERE team_id='T1' FOR UPDATE")
        .execute(&mut *lock)
        .await?;
    let timed_out =
        tokio::time::timeout(Duration::from_secs(3), signed(&app, &event, 0, false)).await?;
    assert_eq!(timed_out.status(), StatusCode::SERVICE_UNAVAILABLE);
    lock.rollback().await?;

    let mut overlap = human();
    overlap["event_id"] = json!("Ev03");
    overlap["event"]["type"] = json!("message");
    let replica = http_app(&app);
    let (a, b) = tokio::time::timeout(Duration::from_millis(950), async {
        tokio::join!(
            signed(&app, &event, 0, false),
            signed(&replica, &overlap, 0, false)
        )
    })
    .await?;
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    assert!(providers.prompts.lock().unwrap().is_empty());
    assert_eq!(
        signed(&replica, &event, 0, false).await.status(),
        StatusCode::OK
    );
    let read = queue::claim(&app).await?.unwrap();
    queue::complete(&app, &read, "done").await?;
    let post = queue::claim(&app).await?.unwrap();
    assert!(queue::mark_sending(&app, &post).await?);
    assert_eq!(
        signed(&app, &echo(post.id), 0, false).await.status(),
        StatusCode::OK
    );
    let rows: Vec<String> = sqlx::query_scalar("SELECT stage FROM queue_runs")
        .fetch_all(&app.db)
        .await?;
    assert_eq!(rows, ["sent"]);
    let mut leave = human();
    leave["event_id"] = json!("Ev04");
    leave["event"] =
        json!({"type":"member_left_channel","channel":"C1","channel_type":"C","user":"UHOOT"});
    assert_eq!(
        signed(&app, &leave, 0, false).await.status(),
        StatusCode::OK
    );
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT active FROM channel_workspace WHERE channel='C1'")
            .fetch_one(&app.db)
            .await?
    );
    app.db.close().await;
    assert_eq!(
        signed(&app, &event, 0, false).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    Ok(())
}

#[tokio::test]
async fn progress_plan_falls_back_to_plain_blocks_only_after_known_rejection() -> Result<()> {
    use axum::{Json, Router, extract::State};
    use std::sync::{Arc, Mutex};
    let captured: Arc<Mutex<Vec<Value>>> = Arc::default();
    async fn slack(
        State(captured): State<Arc<Mutex<Vec<Value>>>>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let kind = body["blocks"][0]["type"].clone();
        captured.lock().unwrap().push(body);
        if kind == "plan" {
            Json(json!({"ok":false,"error":"invalid_blocks"}))
        } else {
            Json(json!({"ok":true,"channel":"C1","ts":"200.000001"}))
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let route = Router::new().fallback(slack).with_state(captured.clone());
    let server = tokio::spawn(async move { axum::serve(listener, route).await });
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(base);
    let snapshot = serde_json::from_value(json!({"title":"Work progress","tasks":[
        {"id":"start","title":"Review the request","status":"complete"},
        {"id":"read","title":"Check available sources","status":"in_progress"}
    ]}))?;
    let mut body = crate::plan::body("C1", ROOT, &snapshot, "active", None);
    let actions = json!({"type":"actions","block_id":"implementer:job:actions"});
    body["blocks"].as_array_mut().unwrap().push(actions.clone());
    assert!(matches!(client.plan_post(&body).await, Delivery::Sent(_)));
    let edit = crate::plan::body("C1", ROOT, &snapshot, "done", Some("200.000001"));
    assert!(matches!(
        client.plan_update(&edit).await,
        EditDelivery::Applied(_)
    ));
    let result = json!({"channel":"C1","thread_ts":ROOT,"blocks":[{"type":"section","text":{"type":"plain_text","text":"Done"}}]});
    assert!(matches!(client.plan_post(&result).await, Delivery::Sent(_)));
    let payloads = captured.lock().unwrap();
    assert_eq!(payloads.len(), 4);
    assert_eq!(payloads[1]["blocks"][1], actions);
    assert_eq!(payloads[3], result);
    assert_eq!(payloads[0]["blocks"][0]["type"], "plan");
    assert_eq!(payloads[1]["thread_ts"], ROOT);
    assert_eq!(
        payloads[1]["blocks"][0]["text"]["text"],
        "Work progress\n✓ Review the request\n› Check available sources"
    );
    assert_eq!(payloads[2]["ts"], "200.000001");
    assert_eq!(
        payloads[2]["blocks"][0]["text"]["text"],
        "Work progress\n✓ Review the request\n✓ Check available sources"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn read_only_lookups_reuse_an_eligible_member_and_live_lookups_always_ask() -> Result<()> {
    use axum::{Json, Router, extract::Query, routing::get};
    use std::{collections::HashMap, sync::atomic::AtomicUsize};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    // 0: an eligible member, 1: a deactivated member, 2: Slack refuses the lookup.
    static ANSWER: AtomicUsize = AtomicUsize::new(0);
    async fn info(Query(query): Query<HashMap<String, String>>) -> Json<Value> {
        ASKED.fetch_add(1, Ordering::Relaxed);
        let answer = ANSWER.load(Ordering::Relaxed);
        if answer == 2 {
            return Json(json!({"ok":false,"error":"fatal_error"}));
        }
        Json(json!({"ok":true,"user":{
            "id":query["user"],"team_id":"T1","name":"member","deleted":answer==1,
            "is_bot":false,"is_restricted":false,"is_ultra_restricted":false,"profile":{}}}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/users.info", get(info))).await
    });
    let asked = || ASKED.load(Ordering::Relaxed);

    // The first read asks Slack; later reads for the same member do not.
    assert!(client.recent_member("U2").await?.eligible);
    assert!(client.recent_member("U2").await?.eligible);
    assert_eq!(asked(), 1);
    // Another member is another question.
    assert!(client.recent_member("U3").await?.eligible);
    assert_eq!(asked(), 2);
    // A live lookup always asks, whatever was just answered.
    assert!(client.member("U2").await?.eligible);
    assert!(client.member("U2").await?.eligible);
    assert_eq!(asked(), 4);

    // A live lookup that finds the member deactivated ends the reuse, and an
    // ineligible answer is never kept: each read asks again.
    ANSWER.store(1, Ordering::Relaxed);
    assert!(client.recent_member("U2").await?.eligible);
    assert!(!client.member("U2").await?.eligible);
    assert!(!client.recent_member("U2").await?.eligible);
    assert!(!client.recent_member("U2").await?.eligible);
    assert_eq!(asked(), 7);

    // A failed lookup is not kept either, and it removes a kept answer.
    assert!(client.recent_member("U3").await?.eligible);
    ANSWER.store(2, Ordering::Relaxed);
    assert!(client.member("U3").await.is_err());
    assert!(client.recent_member("U3").await.is_err());
    assert!(client.recent_member("U2").await.is_err());
    ANSWER.store(0, Ordering::Relaxed);
    assert!(client.recent_member("U3").await?.eligible);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn uncertain_file_completion_checks_the_same_id_and_thread_without_reposting() -> Result<()> {
    use axum::{Json, Router, extract::State, http::Uri};
    type Log = Arc<std::sync::Mutex<Vec<String>>>;
    async fn slack(State(log): State<Log>, uri: Uri) -> (StatusCode, Json<Value>) {
        log.lock().unwrap().push(uri.to_string());
        match uri.path() {
            "/files.completeUploadExternal" => (StatusCode::BAD_GATEWAY, Json(json!({}))),
            "/files.info" => (
                StatusCode::OK,
                Json(json!({"ok":true,"file":{
                    "id":"F123","shares":{"public":{"C1":[{"thread_ts":ROOT}]}}
                }})),
            ),
            _ => (StatusCode::NOT_FOUND, Json(json!({}))),
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let log = Log::default();
    let router = Router::new().fallback(slack).with_state(log.clone());
    let mut client = new(
        reqwest::Client::builder().no_proxy().build()?,
        Arc::new(crate::fixtures::config()),
    );
    client.test_api = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let job = crate::fixtures::job(ROOT);
    let target = FileTarget::from(&job);
    for (id, channel, root, confirmed) in [
        ("F123", "C1", ROOT, true),
        ("F123", "C2", ROOT, false),
        ("F123", "C1", TS, false),
        ("F456", "C1", ROOT, false),
    ] {
        let result = client
            .share_file(
                FileTarget {
                    channel,
                    root,
                    ..target
                },
                "a.png",
                id,
            )
            .await;
        assert_eq!(
            result,
            if confirmed {
                Ok(())
            } else {
                Err(FileError::Failed)
            }
        );
        assert_eq!(
            std::mem::take(&mut *log.lock().unwrap()),
            [
                "/files.completeUploadExternal".to_owned(),
                format!("/files.info?file={id}")
            ]
        );
    }
    server.abort();
    Ok(())
}

#[test]
fn a_pull_request_receipt_never_accepts_a_foreign_or_injected_link() {
    assert_eq!(
        pull_request_link("https://github.com/org/repo/pull/12").as_deref(),
        Some("<https://github.com/org/repo/pull/12|PR #12>")
    );
    for invalid in [
        "https://github.com/owner/repo/pull/0",
        "https://elsewhere.com/org/repo/pull/12",
        "https://github.com/org/repo/pull/12|click>",
        "https://github.com/org/repo/../../pull/12",
    ] {
        assert!(pull_request_link(invalid).is_none());
    }
}
