//! Synthetic data for offline request, authorization and database tests.
use crate::*;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub async fn app(db: PgPool) -> App {
    let cfg = Config {
        team_id: "T1".into(),
        app_id: "A1".into(),
        bot_user_id: "UHOOT".into(),
        generation: 1,
        app_token: "socket-test".into(),
        bot_token: "bot-test".into(),
        client_id: "client".into(),
        client_secret: "secret".into(),
        public_url: "https://hoot.example".into(),
        key_id: "key1".into(),
        key: [7; 32],
        database_url: String::new(),
        bind: "127.0.0.1:0".parse().unwrap(),
    };
    let mut app = App::new(db, cfg).unwrap();
    app.slack = Arc::new(FakeSlack::default());
    app.providers = Arc::new(FakeProviders::default());
    initialize(&app).await.unwrap();
    app
}

#[derive(Default)]
pub struct FakeSlack {
    pub external: AtomicBool,
    pub removed: AtomicBool,
    pub offline: AtomicBool,
    pub socket_unavailable: AtomicBool,
    pub lost: AtomicBool,
    pub sent: Mutex<Vec<(uuid::Uuid, String, String, String)>>,
}

#[async_trait]
impl Slack for FakeSlack {
    async fn verify(&self) -> Result<()> {
        ensure!(!self.removed.load(Ordering::Relaxed), "bot removed");
        Ok(())
    }
    async fn verify_socket(&self) -> Result<()> {
        ensure!(
            !self.socket_unavailable.load(Ordering::Relaxed),
            "socket offline"
        );
        Ok(())
    }
    async fn member(&self, id: &str) -> Result<Member> {
        ensure!(!self.offline.load(Ordering::Relaxed), "Slack offline");
        Ok(Member {
            id: id.to_owned(),
            name: id.to_owned(),
            team_id: "T1".into(),
            eligible: matches!(id, "U1" | "U2" | "U3"),
            admin: matches!(id, "U1" | "U3"),
        })
    }
    async fn channel(&self, id: &str, actor: Option<&str>) -> Result<Channel> {
        self.verify().await?;
        ensure!(
            id == "C1" && !self.external.load(Ordering::Relaxed),
            "channel unavailable"
        );
        if let Some(actor) = actor {
            ensure!(self.member(actor).await?.eligible, "ineligible");
        }
        Ok(Channel {
            id: id.into(),
            name: "engineering".into(),
        })
    }
    async fn channels(&self) -> Result<Vec<Channel>> {
        Ok(vec![self.channel("C1", None).await?])
    }
    async fn post(&self, j: &Job, text: &str) -> Delivery {
        let mut sent = self.sent.lock().unwrap();
        sent.push((j.id, j.actor.clone(), j.root.clone(), text.to_owned()));
        if self.lost.swap(false, Ordering::Relaxed) {
            Delivery::Uncertain
        } else {
            Delivery::Sent(format!("200.{}", sent.len()))
        }
    }
    async fn reconcile(&self, j: &Job) -> Result<Option<String>> {
        Ok(self
            .sent
            .lock()
            .unwrap()
            .iter()
            .position(|s| s.0 == j.id)
            .map(|i| format!("200.{}", i + 1)))
    }
}

#[derive(Default)]
pub struct FakeProviders {
    pub reads: Mutex<Vec<Source>>,
    pub prompts: Mutex<Vec<Value>>,
    pub fail_issues: AtomicBool,
    pub external: Mutex<Vec<String>>,
}
#[async_trait]
impl Providers for FakeProviders {
    async fn models(&self, key: &str) -> Result<Vec<Model>> {
        ensure!(key != "bad", "invalid key");
        Ok(["google/flash", "other/chat", "bad/model"]
            .into_iter()
            .map(|id| Model {
                id: id.into(),
                name: id.into(),
                tools: id == "google/flash",
                chat: id != "bad/model",
            })
            .collect())
    }
    async fn test_model(&self, key: &str, model: &Model) -> Result<()> {
        ensure!(key != "bad" && model.chat, "invalid chat model");
        Ok(())
    }
    async fn verify_sentry(&self, key: &str, source: &Source) -> Result<String> {
        ensure!(
            key != "bad"
                && source.org == "northstar"
                && source.project == "checkout"
                && source.environment == "production"
                && (source.project_id.is_empty() || source.project_id == "42"),
            "wrong target"
        );
        Ok("42".into())
    }
    async fn issues(&self, key: &str, source: &Source, minutes: u32) -> Result<Evidence> {
        self.verify_sentry(key, source).await?;
        self.reads.lock().unwrap().push(source.clone());
        ensure!(!self.fail_issues.load(Ordering::Relaxed), "unavailable");
        Ok(Evidence {
            minutes,
            from: "2026-01-01T00:00:00Z".into(),
            to: "2026-01-01T00:30:00Z".into(),
            issues: vec![Issue {
                id: "17".into(),
                title: "Payment timeout".into(),
                count: 42,
                url: providers::sentry_url(source, "17")?,
            }],
        })
    }
    async fn read_external(
        &self,
        key: &str,
        target: &providers::apps::Target,
        id: Option<&str>,
    ) -> Result<providers::apps::Summary> {
        ensure!(key.starts_with("fixture-secret"), "bad key");
        if let Some(issue) = id {
            ensure!(issue == "ENG-42", "wrong issue");
        }
        self.external.lock().unwrap().push(target.id().into());
        Ok(providers::apps::Summary {
            data: json!({"state":"OK"}),
            link: format!("https://example.org/{}", target.provider()),
        })
    }
    async fn chat(&self, _key: &str, request: &Value) -> Result<Value> {
        self.prompts.lock().unwrap().push(request.clone());
        let messages = request["messages"].as_array().unwrap();
        let prior = messages.iter().filter(|m| m["role"] == "user").count() - 1;
        let choice = if request.get("tools").is_some()
            && messages.last().unwrap()["role"] == "user"
            && prior == 0
        {
            let (name, args) = match messages.last().unwrap()["content"].as_str().unwrap() {
                "Linear status" => ("linear_issue", r#"{"identifier":"ENG-42"}"#),
                "Datadog status" => ("datadog_monitors", "{}"),
                _ => ("sentry_issues", r#"{"minutes":30}"#),
            };
            json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
                "id":"call","type":"function","function":{"name":name,"arguments":args}
            }]}})
        } else {
            json!({"finish_reason":"stop","message":{"role":"assistant",
                "content":format!("42 timeouts. Earlier answers: {prior}")}})
        };
        Ok(
            json!({"choices":[choice],"model":request["model"],"id":"simulated",
            "usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"cost":0.001}}),
        )
    }
}
