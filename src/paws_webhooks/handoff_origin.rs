//! Return-path receipts for verified Linear handoffs. Only Hoot can write a
//! receipt; signed Paws events can never choose a Slack identity or audience.
use super::Settings;
use crate::{App, Delivery};
use anyhow::Result;

#[derive(sqlx::FromRow)]
struct Notice {
    event_id: String,
    kind: String,
    actor: String,
    channel: String,
    thread_ts: String,
    scope_revision: i64,
    connection_id: String,
    connection_revision: i64,
    plugin_revision: i64,
    grant_resource: serde_json::Value,
    answered: bool,
    personal_connection_revision: i64,
    personal_grant_generation: i64,
    binding_revision: i64,
    issue_identifier: String,
    linear_user_id: uuid::Uuid,
    linear_organization_id: uuid::Uuid,
}

impl Notice {
    async fn allowed(&self, app: &App) -> Result<bool> {
        let cfg = &app.config;
        let member = app.slack.member(&self.actor).await?;
        if !member.eligible
            || member.team_id != cfg.team_id
            || member.id != self.actor
            || app
                .slack
                .channel(&self.channel, Some(&self.actor))
                .await?
                .id
                != self.channel
        {
            return Ok::<bool, anyhow::Error>(false);
        }
        if !crate::channels::network_allowed(
            app,
            &cfg.team_id,
            cfg.generation,
            &self.channel,
            "https://api.linear.app",
        )
        .await?
        {
            return Ok::<bool, anyhow::Error>(false);
        }
        // The channel grant, both installations and the connection settings
        // must be exactly the ones the hand-off was recorded under, and the
        // requester must still hold a personal link under those settings.
        let linked: Option<i64> = sqlx::query_scalar(
            "SELECT p.grant_generation FROM channel_workspace w
              JOIN channel_grants g USING(team_id,generation,channel,scope_revision)
              JOIN plugin_installations i USING(team_id,plugin_id)
              JOIN connection_credentials c ON c.team_id=w.team_id AND c.provider=g.plugin_id
              JOIN plugin_settings ps ON ps.team_id=w.team_id AND ps.plugin_id=g.plugin_id AND ps.connection_id=g.connection_id
              JOIN personal_plugin_grants p ON p.team_id=w.team_id AND p.workspace_generation=w.generation
                AND p.actor=$9 AND p.plugin_id=g.plugin_id AND p.connection_id=g.connection_id
              WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.scope_revision=$4
                AND w.active AND g.approved AND g.plugin_id='linear' AND g.operation='write'
                AND g.connection_id=$5 AND g.connection_revision=$6 AND g.resource=$7
                AND i.state='enabled' AND i.revision=$8 AND c.revision=$6 AND NOT c.needs_reconnect
                AND ps.revision=$11 AND p.connection_revision=$11 AND p.grant_generation>=$10 AND p.ciphertext IS NOT NULL
              LIMIT 1",
        )
        .bind(&cfg.team_id).bind(cfg.generation).bind(&self.channel).bind(self.scope_revision)
        .bind(&self.connection_id).bind(self.connection_revision).bind(&self.grant_resource)
        .bind(self.plugin_revision).bind(&self.actor).bind(self.personal_grant_generation).bind(self.personal_connection_revision).fetch_optional(&app.db).await?;
        let Some(linked) = linked else {
            return Ok(false);
        };
        if linked == self.personal_grant_generation {
            // The very link the hand-off was made with.
            return Ok(true);
        }
        // The requester linked again since the hand-off, which every expired
        // link requires. The notice still reaches them when the new link is
        // for the same account in the same organization, and only then.
        let current = crate::settings::personal_oauth::handoff::linked_identity(
            app,
            &self.actor,
            &self.connection_id,
        )
        .await?;
        Ok(current.is_some_and(|current| {
            current.fence.grant_generation >= linked
                && current.fence.connection_revision == self.personal_connection_revision
                && current.user == self.linear_user_id
                && current.organization == self.linear_organization_id
        }))
    }

    fn message(&self) -> String {
        let update = if self.kind == "pull_request.ready" {
            "Paws reported that your pull request passed its required checks and was ready for review."
        } else {
            "Paws raised a question on your issue. Check the issue to see whether it still needs an answer."
        };
        // The issue link is formed from the accepted Linear response in the
        // local receipt; the webhook cannot replace it with an arbitrary URL.
        format!(
            "{update}\nLinear issue: https://linear.app/issue/{}\nOriginal Slack thread: https://app.slack.com/archives/{}/p{}",
            self.issue_identifier,
            self.channel,
            self.thread_ts.replace('.', "")
        )
    }
}

pub(super) async fn cleanup(app: &App) -> Result<()> {
    sqlx::query(
        "DELETE FROM linear_paws_notification_origins
        WHERE team_id=$1 AND generation=$2 AND expires_at<clock_timestamp()",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(super) async fn drain(app: &App, s: &Settings, binding: Option<uuid::Uuid>) -> Result<()> {
    let Some(binding) = binding else {
        return Ok(());
    };
    let cfg = &app.config;
    let mut tx = app.db.begin().await?;
    let row: Option<Notice> = sqlx::query_as(
        "SELECT e.event_id,e.kind,o.actor,o.channel,o.thread_ts,o.scope_revision,o.connection_id,
            o.connection_revision,o.plugin_revision,o.grant_resource,
            o.personal_connection_revision,o.personal_grant_generation,o.binding_revision,o.issue_identifier,
            o.linear_user_id,o.linear_organization_id,
            EXISTS(SELECT 1 FROM paws_notification_events a
              WHERE a.team_id=e.team_id AND a.generation=e.generation AND a.subscription=e.subscription
                AND a.scope_tag=e.scope_tag AND a.issue_id=e.issue_id AND a.question_id=e.question_id
                AND COALESCE(a.project_id,$6)=o.project_id
                AND a.kind='question.answered') AS answered
         FROM paws_notification_events e
         JOIN linear_paws_notification_origins o USING(team_id,generation,subscription,issue_id,scope_tag)
         WHERE e.team_id=$1 AND e.generation=$2 AND e.subscription=$3 AND e.scope_tag=$4
           AND o.workspace_id=$5 AND ($6::text IS NULL OR o.project_id=$6)
           AND o.project_id=COALESCE(e.project_id,$6) AND o.binding_id=$7
           AND o.expires_at>clock_timestamp()
           AND e.state='pending' AND e.expires_at>clock_timestamp() AND e.retry_at<=clock_timestamp()
           AND e.kind IN ('pull_request.ready','question.opened')
           AND NOT EXISTS(SELECT 1 FROM paws_notification_origins p
             WHERE p.team_id=e.team_id AND p.generation=e.generation AND p.subscription=e.subscription
               AND p.issue_id=e.issue_id AND p.expires_at>clock_timestamp())
         ORDER BY e.expires_at,e.event_id LIMIT 1 FOR UPDATE OF e SKIP LOCKED",
    )
    .bind(&cfg.team_id).bind(cfg.generation).bind(&s.subscription).bind(s.scope_tag())
    .bind(&s.workspace).bind(&s.project).bind(binding).fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return Ok(()) };
    let persist = |state: &'static str| {
        sqlx::query(
            "UPDATE paws_notification_events SET state=$1
             WHERE team_id=$2 AND generation=$3 AND subscription=$4 AND event_id=$5",
        )
        .bind(state)
        .bind(&cfg.team_id)
        .bind(cfg.generation)
        .bind(&s.subscription)
        .bind(&row.event_id)
    };
    persist("reserved").execute(&mut *tx).await?;
    tx.commit().await?;
    let status = if row.answered {
        "discarded"
    } else {
        let allowed = async {
            if !row.allowed(app).await? {
                return Ok::<bool, anyhow::Error>(false);
            }
            let binding = super::setup::current_binding(app, binding).await?;
            Ok(binding.settings.scope_tag() == s.scope_tag()
                && binding.revision == row.binding_revision)
        };
        match allowed.await {
            Ok(true) => match app.slack.paws_notice(&row.actor, &row.message()).await {
                Delivery::Sent(_) => "sent",
                Delivery::Uncertain => "uncertain",
                // V1 deliberately doesn't resend an ambiguous private DM.
                Delivery::Retry | Delivery::Rejected => "discarded",
            },
            Ok(false) => "discarded",
            Err(_) => {
                // No Slack write was attempted. Retry transient access lookups
                // using the same bounded window as the existing inbox.
                sqlx::query(
                    "UPDATE paws_notification_events SET
                        state=CASE WHEN attempts<2 THEN 'pending' ELSE 'discarded' END,
                        attempts=attempts+1, retry_at=clock_timestamp()+interval '10 seconds'*(attempts+1)
                     WHERE team_id=$1 AND generation=$2 AND subscription=$3 AND event_id=$4",
                )
                .bind(&cfg.team_id).bind(cfg.generation).bind(&s.subscription).bind(&row.event_id)
                .execute(&app.db).await?;
                return Ok(());
            }
        }
    };
    persist(status).execute(&app.db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paws_webhooks::{
        LinearOrigin, issue_event, record_linear_origin, require_origin_binding,
        setup::paired_origin_fixture,
        tests::{ISSUE, settings, signed},
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;
    use uuid::Uuid;
    const PROJECT: &str = "1fac05ef-ab3a-4809-a7e4-63e278b61a8f";
    const OTHER_PROJECT: &str = "261c683e-fadd-498c-a563-a1cd15fae702";

    async fn send(app: &App, s: &Settings, binding: Uuid, event: Value) -> StatusCode {
        let body = serde_json::to_vec(&event).unwrap();
        let mut req = Request::post(format!("/api/integrations/paws/v1/webhooks/{binding}"))
            .body(Body::from(body.clone()))
            .unwrap();
        *req.headers_mut() = signed(
            s,
            event["id"].as_str().unwrap(),
            &body,
            chrono::Utc::now().timestamp(),
        );
        crate::web::router(app.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status()
    }

    fn question(kind: &str, id: &str, project: &str) -> Value {
        let mut event = issue_event();
        event["id"] = json!(format!("{kind}-{id}-{project}").replace('.', "_"));
        event["type"] = json!(kind);
        event["project_id"] = json!(project);
        event["data"] = json!({"issue_id":ISSUE, "issue_key":"DEMO-2",
            "question_id":id, "url":"https://linear.app/issue/DEMO-2",
            "session_id":"demo_session"});
        event
    }

    async fn grant_channel(app: &App) {
        sqlx::raw_sql("UPDATE workspace SET active=true,channel='C1';
            INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
            SELECT team_id,generation,channel,'Engineering',true,scope_revision,'mentions' FROM workspace
            ON CONFLICT(team_id,generation,channel) DO UPDATE SET active=true;
            INSERT INTO plugin_versions(team_id,plugin_id,digest,payload,publisher,release,source,reviewed,approval)
            VALUES('T1','linear',encode(sha256('fixture'::bytea),'hex'),'fixture','fixture','test-return-path','embedded',true,'{}')
            ON CONFLICT DO NOTHING;
            INSERT INTO plugin_installations(team_id,plugin_id,digest,revision,epoch,state)
            VALUES('T1','linear',encode(sha256('fixture'::bytea),'hex'),1,1,'enabled')
            ON CONFLICT(team_id,plugin_id) DO UPDATE SET state='enabled',revision=1;
            INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext)
            VALUES('T1','linear',1,'fixture',decode(repeat('aa',24),'hex'),decode(repeat('bb',24),'hex'))
            ON CONFLICT(team_id,provider) DO NOTHING;
            INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,connection_revision,approved)
            SELECT team_id,generation,channel,scope_revision,'linear','shared','write','{}',1,true
            FROM channel_settings WHERE channel='C1'
            ON CONFLICT(team_id,generation,channel,plugin_id,connection_id,operation)
            DO UPDATE SET approved=true,resource='{}',connection_revision=1;")
            .execute(&app.db).await.unwrap();
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn personal_linear_return_uses_exact_proof_and_requester(db: sqlx::PgPool) {
        let mut app = crate::fixtures::app(db).await;
        let slack = Arc::new(crate::fixtures::FakeSlack::default());
        app.slack = slack.clone();
        let mut s = settings();
        s.project = None;
        let binding = paired_origin_fixture(&app, &s).await;
        grant_channel(&app).await;
        sqlx::raw_sql("INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,settings,updated_by)
                VALUES('T1','linear','shared',5,repeat('a',64),'{}','U1');
            INSERT INTO personal_plugin_grants(team_id,workspace_generation,actor,plugin_id,connection_id,
                connection_revision,grant_generation,key_id,nonce,ciphertext)
            SELECT team_id,generation,'U1','linear','shared',5,7,'fixture',decode(repeat('cc',24),'hex'),decode(repeat('dd',24),'hex')
            FROM workspace WHERE team_id='T1';")
            .execute(&app.db).await.unwrap();
        let scope_revision: i64 =
            sqlx::query_scalar("SELECT scope_revision FROM channel_settings WHERE channel='C1'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        let issue = Uuid::parse_str(ISSUE).unwrap();
        let linear_user = Uuid::new_v4();
        let linear_organization = Uuid::new_v4();
        let resource = json!({});
        let pinned = require_origin_binding(
            &app,
            binding,
            &s.workspace,
            Uuid::parse_str(PROJECT).unwrap(),
        )
        .await
        .unwrap();
        let origin = |thread_ts| LinearOrigin {
            binding: &pinned,
            paws_workspace: &s.workspace,
            paws_project: Uuid::parse_str(PROJECT).unwrap(),
            issue,
            issue_identifier: "DEMO-2",
            linear_user,
            linear_organization,
            actor: "U1",
            channel: "C1",
            thread_ts,
            scope_revision,
            connection_id: "shared",
            connection_revision: 1,
            plugin_revision: 1,
            grant_resource: &resource,
            personal_connection_revision: 5,
            personal_grant_generation: 7,
        };

        let mut ready = issue_event();
        ready["project_id"] = json!(PROJECT);
        assert_eq!(
            send(&app, &s, binding, ready.clone()).await,
            StatusCode::ACCEPTED
        );
        drain(&app, &s, Some(binding)).await.unwrap();
        assert!(slack.paws_notices.lock().unwrap().is_empty());
        record_linear_origin(&app, origin("123.000456"))
            .await
            .unwrap();
        record_linear_origin(&app, origin("123.000456"))
            .await
            .unwrap();
        assert!(
            record_linear_origin(&app, origin("456.000123"))
                .await
                .is_err()
        );

        assert_eq!(send(&app, &s, binding, ready).await, StatusCode::ACCEPTED);
        assert_eq!(
            send(
                &app,
                &s,
                binding,
                question("question.opened", "wrong", OTHER_PROJECT)
            )
            .await,
            StatusCode::ACCEPTED
        );
        for _ in 0..2 {
            drain(&app, &s, Some(binding)).await.unwrap();
        }
        {
            let notices = slack.paws_notices.lock().unwrap();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].0, "U1");
            assert!(notices[0].1.contains("https://linear.app/issue/DEMO-2"));
            assert!(notices[0].1.contains("/archives/C1/p123000456"));
        }
        for kind in ["question.answered", "question.opened"] {
            assert_eq!(
                send(&app, &s, binding, question(kind, "answered", PROJECT)).await,
                StatusCode::ACCEPTED
            );
        }
        drain(&app, &s, Some(binding)).await.unwrap();
        assert_eq!(slack.paws_notices.lock().unwrap().len(), 1);
        assert_eq!(
            send(
                &app,
                &s,
                binding,
                question("question.opened", "revoked", PROJECT)
            )
            .await,
            StatusCode::ACCEPTED
        );
        sqlx::query("UPDATE personal_plugin_grants SET grant_generation=8,key_id=NULL,nonce=NULL,ciphertext=NULL WHERE actor='U1'")
            .execute(&app.db).await.unwrap();
        drain(&app, &s, Some(binding)).await.unwrap();
        assert_eq!(slack.paws_notices.lock().unwrap().len(), 1);
        assert!(
            record_linear_origin(&app, origin("123.000456"))
                .await
                .is_err()
        );
    }

    /// A member who links the same Linear account again still hears about the
    /// issues they handed off before. Another account or no link does not.
    #[sqlx::test(migrations = "./migrations")]
    async fn relinking_the_same_linear_account_keeps_earlier_notices(db: sqlx::PgPool) {
        use crate::settings::personal_oauth::handoff::{fixture, relink_fixture};
        let mut app = crate::fixtures::app(db).await;
        let slack = Arc::new(crate::fixtures::FakeSlack::default());
        app.slack = slack.clone();
        let mut s = settings();
        s.project = None;
        let binding = paired_origin_fixture(&app, &s).await;
        grant_channel(&app).await;
        let project = Uuid::parse_str(PROJECT).unwrap();
        // Links U2 to Linear user 105 in organization 101.
        fixture(&mut app, binding, s.workspace.clone(), project)
            .await
            .unwrap();
        let (linear_user, linear_organization) = (Uuid::from_u128(105), Uuid::from_u128(101));
        let fence = relink_fixture(&app, "U2", Some(linear_user)).await.unwrap();
        let scope_revision: i64 =
            sqlx::query_scalar("SELECT scope_revision FROM channel_settings WHERE channel='C1'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        let resource = json!({});
        let pinned = require_origin_binding(&app, binding, &s.workspace, project)
            .await
            .unwrap();
        record_linear_origin(
            &app,
            LinearOrigin {
                binding: &pinned,
                paws_workspace: &s.workspace,
                paws_project: project,
                issue: Uuid::parse_str(ISSUE).unwrap(),
                issue_identifier: "DEMO-2",
                linear_user,
                linear_organization,
                actor: "U2",
                channel: "C1",
                thread_ts: "123.000456",
                scope_revision,
                connection_id: "shared",
                connection_revision: 1,
                plugin_revision: 1,
                grant_resource: &resource,
                personal_connection_revision: fence.connection_revision,
                personal_grant_generation: fence.grant_generation,
            },
        )
        .await
        .unwrap();
        let notices = || slack.paws_notices.lock().unwrap().len();
        let ask = |id: &'static str| {
            let (app, s) = (&app, &s);
            async move {
                let event = question("question.opened", id, PROJECT);
                assert_eq!(send(app, s, binding, event).await, StatusCode::ACCEPTED);
                drain(app, s, Some(binding)).await.unwrap();
            }
        };

        ask("same-link").await;
        assert_eq!(notices(), 1);
        // The same Linear account, linked again: a newer grant generation.
        let again = relink_fixture(&app, "U2", Some(linear_user)).await.unwrap();
        assert!(again.grant_generation > fence.grant_generation);
        ask("linked-again").await;
        assert_eq!(notices(), 2);
        // Another Linear account is not the one that handed the issue off.
        relink_fixture(&app, "U2", Some(Uuid::from_u128(106)))
            .await
            .unwrap();
        ask("other-account").await;
        assert_eq!(notices(), 2);
        relink_fixture(&app, "U2", Some(linear_user)).await.unwrap();
        ask("back-again").await;
        assert_eq!(notices(), 3);
        // Unlinking stops the notices, as before.
        relink_fixture(&app, "U2", None).await.unwrap();
        ask("unlinked").await;
        assert_eq!(notices(), 3);
        assert_eq!(slack.paws_notices.lock().unwrap()[2].0, "U2");
    }
}
