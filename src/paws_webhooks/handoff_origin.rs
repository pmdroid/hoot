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
            return Ok(false);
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
            return Ok(false);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM channel_workspace w
              JOIN channel_grants g USING(team_id,generation,channel,scope_revision)
              JOIN plugin_installations i USING(team_id,plugin_id)
              JOIN connection_credentials c ON c.team_id=w.team_id AND c.provider=g.plugin_id
              WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.scope_revision=$4
                AND w.active AND g.approved AND g.plugin_id='linear' AND g.operation='write'
                AND g.connection_id=$5 AND g.connection_revision=$6 AND g.resource=$7
                AND i.state='enabled' AND i.revision=$8 AND c.revision=$6 AND NOT c.needs_reconnect)",
        )
        .bind(&cfg.team_id).bind(cfg.generation).bind(&self.channel).bind(self.scope_revision)
        .bind(&self.connection_id).bind(self.connection_revision).bind(&self.grant_resource)
        .bind(self.plugin_revision).fetch_one(&app.db).await?)
    }

    fn message(&self) -> String {
        let update = if self.kind == "pull_request.ready" {
            "Paws reported that your pull request passed its required checks and was ready for review."
        } else {
            "Paws raised a question on your issue. Check the issue to see whether it still needs an answer."
        };
        // Link only to the local thread. An event does not prove that the
        // requester still has access to the source issue or pull request.
        format!(
            "{update}\nOriginal Slack thread: https://app.slack.com/archives/{}/p{}",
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
    let cfg = &app.config;
    let mut tx = app.db.begin().await?;
    let row: Option<Notice> = sqlx::query_as(
        "SELECT e.event_id,e.kind,o.actor,o.channel,o.thread_ts,o.scope_revision,o.connection_id,
            o.connection_revision,o.plugin_revision,o.grant_resource,
            EXISTS(SELECT 1 FROM paws_notification_events a
              WHERE a.team_id=e.team_id AND a.generation=e.generation AND a.subscription=e.subscription
                AND a.scope_tag=e.scope_tag AND a.issue_id=e.issue_id AND a.question_id=e.question_id
                AND COALESCE(a.project_id,$6)=o.project_id
                AND a.kind='question.answered') AS answered
         FROM paws_notification_events e
         JOIN linear_paws_notification_origins o USING(team_id,generation,subscription,issue_id,scope_tag)
         WHERE e.team_id=$1 AND e.generation=$2 AND e.subscription=$3 AND e.scope_tag=$4
           AND o.workspace_id=$5 AND ($6::text IS NULL OR o.project_id=$6)
           AND o.project_id=COALESCE(e.project_id,$6)
           AND o.expires_at>clock_timestamp()
           AND e.state='pending' AND e.expires_at>clock_timestamp() AND e.retry_at<=clock_timestamp()
           AND e.kind IN ('pull_request.ready','question.opened')
           AND NOT EXISTS(SELECT 1 FROM paws_notification_origins p
             WHERE p.team_id=e.team_id AND p.generation=e.generation AND p.subscription=e.subscription
               AND p.issue_id=e.issue_id AND p.expires_at>clock_timestamp())
         ORDER BY e.expires_at,e.event_id LIMIT 1 FOR UPDATE OF e SKIP LOCKED",
    )
    .bind(&cfg.team_id).bind(cfg.generation).bind(&s.subscription).bind(s.scope_tag())
    .bind(&s.workspace).bind(&s.project).fetch_optional(&mut *tx).await?;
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
                return Ok(false);
            }
            if let Some(id) = binding {
                return super::setup::still_active(app, id, &s.scope_tag()).await;
            }
            Ok(true)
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
        issue_event, send_fixture_event,
        tests::{ISSUE, settings},
    };
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use std::sync::Arc;

    async fn seed(app: &App, workspace: &str, project: &str) {
        let s = app.paws_notifications.as_ref().unwrap();
        sqlx::query(
            "INSERT INTO linear_paws_notification_origins
            (team_id,generation,subscription,workspace_id,project_id,issue_id,scope_tag,
            actor,channel,thread_ts,scope_revision,connection_id,connection_revision,
            plugin_revision,grant_resource)
            SELECT team_id,generation,$1,$2,$3,$4,$5,'U1',channel,'123.000456',scope_revision,
                'shared',1,1,'{}' FROM channel_settings WHERE channel='C1'",
        )
        .bind(&s.subscription)
        .bind(workspace)
        .bind(project)
        .bind(uuid::Uuid::parse_str(ISSUE).unwrap())
        .bind(s.scope_tag())
        .execute(&app.db)
        .await
        .unwrap();
    }

    fn question_event(kind: &str, question: &str) -> Value {
        let mut event = issue_event();
        event["id"] = json!(format!("{kind}-{question}").replace('.', "_"));
        event["type"] = json!(kind);
        event["data"] = json!({"issue_id":ISSUE, "issue_key":"DEMO-2",
            "question_id":question, "url":"https://linear.app/issue/DEMO-2",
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
    async fn workspace_events_require_same_project_and_current_origin(db: sqlx::PgPool) {
        const PROJECT: &str = "1fac05ef-ab3a-4809-a7e4-63e278b61a8f";
        const OTHER: &str = "261c683e-fadd-498c-a563-a1cd15fae702";
        let mut app = crate::fixtures::app(db).await;
        let slack = Arc::new(crate::fixtures::FakeSlack::default());
        app.slack = slack.clone();
        let mut setting = settings();
        let old_scope = setting.scope_tag();
        setting.project = None;
        assert_ne!(setting.scope_tag(), old_scope);
        app.paws_notifications = Some(Arc::new(setting));
        let s = app.paws_notifications.as_ref().unwrap();
        grant_channel(&app).await;
        seed(&app, &s.workspace, PROJECT).await;

        let mut wrong_project = question_event("question.opened", "wrong_project");
        wrong_project["project_id"] = json!(OTHER);
        assert_eq!(
            send_fixture_event(&app, &wrong_project).await,
            StatusCode::ACCEPTED
        );
        drain(&app, s, None).await.unwrap();
        assert!(slack.paws_notices.lock().unwrap().is_empty());

        let mut different_answer = question_event("question.answered", "q_first");
        different_answer["project_id"] = json!(OTHER);
        assert_eq!(
            send_fixture_event(&app, &different_answer).await,
            StatusCode::ACCEPTED
        );
        let mut matched = question_event("question.opened", "q_first");
        matched["project_id"] = json!(PROJECT);
        assert_eq!(
            send_fixture_event(&app, &matched).await,
            StatusCode::ACCEPTED
        );
        drain(&app, s, None).await.unwrap();
        let notices = slack.paws_notices.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "U1");
        assert!(notices[0].1.contains("Original Slack thread"));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn linear_notification_receipt_requires_exact_scope_and_notifies_only_once(
        db: sqlx::PgPool,
    ) {
        let mut app = crate::fixtures::app(db).await;
        let slack = Arc::new(crate::fixtures::FakeSlack::default());
        app.slack = slack.clone();
        app.paws_notifications = Some(Arc::new(settings()));
        let s = app.paws_notifications.as_ref().unwrap();
        grant_channel(&app).await;
        let mut ignored = issue_event();
        ignored["type"] = json!("pull_request.opened");
        ignored["data"]["future_attribute"] = json!(true);
        assert_eq!(
            send_fixture_event(&app, &ignored).await,
            StatusCode::NO_CONTENT
        );
        ignored["project_id"] = json!("another_project");
        assert_eq!(
            send_fixture_event(&app, &ignored).await,
            StatusCode::BAD_REQUEST
        );

        let event = issue_event();
        seed(&app, "wrong_workspace", s.project.as_deref().unwrap()).await;
        for _ in 0..2 {
            assert_eq!(send_fixture_event(&app, &event).await, StatusCode::ACCEPTED);
        }
        drain(&app, s, None).await.unwrap();
        assert!(slack.paws_notices.lock().unwrap().is_empty());
        seed(&app, &s.workspace, s.project.as_deref().unwrap()).await;

        let (first, concurrent) = tokio::join!(drain(&app, s, None), drain(&app, s, None));
        first.unwrap();
        concurrent.unwrap();
        assert_eq!(
            slack.paws_notices.lock().unwrap().as_slice(),
            [("U1".into(), "Paws reported that your pull request passed its required checks and was ready for review.\nOriginal Slack thread: https://app.slack.com/archives/C1/p123000456".into())]
        );

        for kind in ["question.answered", "question.opened"] {
            let event = question_event(kind, "q_first");
            assert_eq!(send_fixture_event(&app, &event).await, StatusCode::ACCEPTED);
        }
        drain(&app, s, None).await.unwrap();
        assert_eq!(slack.paws_notices.lock().unwrap().len(), 1);
        let suppressed: String = sqlx::query_scalar(
            "SELECT state FROM paws_notification_events WHERE event_id='question_opened-q_first'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(suppressed, "discarded");

        // A new question must not be suppressed by a different question's answer,
        // but dropping the original channel grant still blocks delivery.
        let event = question_event("question.opened", "q_second");
        assert_eq!(send_fixture_event(&app, &event).await, StatusCode::ACCEPTED);
        sqlx::query(
            "UPDATE channel_grants SET approved=false WHERE plugin_id='linear' AND channel='C1'",
        )
        .execute(&app.db)
        .await
        .unwrap();
        drain(&app, s, None).await.unwrap();
        assert_eq!(slack.paws_notices.lock().unwrap().len(), 1);
        let denied: String = sqlx::query_scalar(
            "SELECT state FROM paws_notification_events WHERE event_id='question_opened-q_second'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(denied, "discarded");
    }
}
