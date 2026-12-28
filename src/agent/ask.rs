use super::Failure;
use crate::{App, Job, worker};
use rig_agent::tool::{Tool, ToolContext, ToolOutput};
use rig_core::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, sync::Mutex, time::Duration};
use tokio::sync::oneshot;
use uuid::Uuid;

pub(crate) const NAME: &str = "ask_user";
const PREFIX: &str = "hoot_ask";
const PICK: &str = "hoot_ask_pick";
const SEND: &str = "hoot_ask_send";
const TEXT: &str = "hoot_ask_text";
const PATIENCE: Duration = Duration::from_secs(60 * 60);
const DESCRIPTION: &str = "Ask the requester a question in this Slack thread and wait for the answer, with your sandbox and running servers kept as they are. Use it when a decision is theirs or you are blocked, and after building something to ask what to change next. Pick the kind that fits: buttons (1 to 5 options) for a quick choice, radio (1 to 10) for one of a few, select (1 to 25) for one of many, checkboxes (1 to 10) or multiselect (1 to 25) when several can apply, and without options date, time, datetime, person (returns a Slack user ID) or text. The requester can always type their own answer instead. Set private, or to with a Slack user ID of another member of this channel, to send it as a direct message only that person can answer: use that when not everyone in the thread should see or answer it. Waits up to one hour.";

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Buttons,
    Select,
    Multiselect,
    Checkboxes,
    Radio,
    Date,
    Time,
    Datetime,
    Person,
    Text,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    #[schemars(length(min = 1, max = 2000))]
    question: String,
    kind: Kind,
    #[serde(default)]
    #[schemars(length(max = 25))]
    options: Vec<String>,
    #[serde(default)]
    private: bool,
    to: Option<String>,
}

impl Question {
    fn valid(&self) -> bool {
        let count = self.options.len();
        let fits = match self.kind {
            Kind::Buttons => (1..=5).contains(&count),
            Kind::Select | Kind::Multiselect => (1..=25).contains(&count),
            Kind::Checkboxes | Kind::Radio => (1..=10).contains(&count),
            Kind::Date | Kind::Time | Kind::Datetime | Kind::Person | Kind::Text => count == 0,
        };
        fits && !self.question.trim().is_empty()
            && self.question.chars().count() <= 2000
            && self
                .options
                .iter()
                .all(|o| !o.trim().is_empty() && o.chars().count() <= 75)
    }

    fn recipient<'a>(&'a self, requester: &'a str) -> Option<&'a str> {
        match &self.to {
            Some(to) => Some(to),
            None => self.private.then_some(requester),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str::<Self>(raw).ok().filter(Self::valid)
    }

    fn blocks(&self, ticket: Uuid) -> Value {
        let plain = |text: &str| json!({"type":"plain_text","text":text,"emoji":false});
        let options: Vec<_> = self
            .options
            .iter()
            .enumerate()
            .map(|(index, label)| json!({"text":plain(label),"value":index.to_string()}))
            .collect();
        let block = |part: &str| format!("{PREFIX}:{ticket}:{part}");
        let send = json!({"type":"button","action_id":SEND,"style":"primary",
            "text":plain("Send"),"value":"send"});
        let elements = match self.kind {
            Kind::Buttons => Some(
                self.options
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        json!({"type":"button","action_id":format!("{PICK}:{index}"),
                            "text":plain(label),"value":index.to_string()})
                    })
                    .collect::<Vec<_>>(),
            ),
            Kind::Select => Some(vec![json!({"type":"static_select","action_id":PICK,
                "options":options,"placeholder":plain("Choose one")})]),
            Kind::Multiselect => Some(vec![
                json!({"type":"multi_static_select","action_id":PICK,
                    "options":options,"placeholder":plain("Choose any")}),
                send,
            ]),
            Kind::Checkboxes => Some(vec![
                json!({"type":"checkboxes","action_id":PICK,"options":options}),
                send,
            ]),
            Kind::Radio => Some(vec![
                json!({"type":"radio_buttons","action_id":PICK,"options":options}),
            ]),
            Kind::Date => Some(vec![json!({"type":"datepicker","action_id":PICK})]),
            Kind::Time => Some(vec![json!({"type":"timepicker","action_id":PICK})]),
            Kind::Datetime => Some(vec![json!({"type":"datetimepicker","action_id":PICK})]),
            Kind::Person => Some(vec![json!({"type":"users_select","action_id":PICK,
                "placeholder":plain("Choose a person")})]),
            Kind::Text => None,
        };
        let mut blocks = vec![json!({"type":"section","text":plain(&self.question)})];
        if let Some(elements) = elements {
            blocks.push(json!({"type":"actions","block_id":block("options"),"elements":elements}));
        }
        blocks.push(json!({"type":"input","block_id":block("text"),"dispatch_action":true,
            "label":plain(if self.kind == Kind::Text { "Your answer" } else { "Or type an answer, then press Enter" }),
            "element":{"type":"plain_text_input","action_id":TEXT}}));
        Value::Array(blocks)
    }

    fn answer(&self, p: &Value, action: &Value) -> Option<Vec<String>> {
        let label = |option: &Value| {
            let index: usize = option["value"].as_str()?.parse().ok()?;
            self.options.get(index).cloned()
        };
        let id = action["action_id"].as_str()?;
        if id == TEXT {
            let typed = action["value"].as_str()?.trim();
            return (!typed.is_empty()).then(|| vec![typed.chars().take(4000).collect()]);
        }
        match self.kind {
            Kind::Buttons if id.starts_with(PICK) => Some(vec![label(action)?]),
            Kind::Select | Kind::Radio if id == PICK => {
                Some(vec![label(&action["selected_option"])?])
            }
            Kind::Date if id == PICK => Some(vec![action["selected_date"].as_str()?.to_owned()]),
            Kind::Time if id == PICK => Some(vec![action["selected_time"].as_str()?.to_owned()]),
            Kind::Datetime if id == PICK => {
                let seconds = action["selected_date_time"].as_i64()?;
                Some(vec![
                    chrono::DateTime::from_timestamp(seconds, 0)?.to_rfc3339(),
                ])
            }
            Kind::Person if id == PICK => Some(vec![action["selected_user"].as_str()?.to_owned()]),
            Kind::Multiselect | Kind::Checkboxes if id == SEND => {
                let picked = p["state"]["values"]
                    .as_object()?
                    .values()
                    .find_map(|block| block[PICK]["selected_options"].as_array())?;
                let labels = picked.iter().map(label).collect::<Option<Vec<_>>>()?;
                (!labels.is_empty()).then_some(labels)
            }
            _ => None,
        }
    }
}

struct Pending {
    actor: String,
    channel: String,
    message: String,
    question: Question,
    reply: oneshot::Sender<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Questions(Mutex<HashMap<Uuid, Pending>>);

enum Outcome {
    Answered {
        message: String,
        question: String,
        answer: Vec<String>,
    },
    NotTheirs,
    Gone,
    Ignored,
}

impl Questions {
    fn take(&self, ticket: Uuid, p: &Value, action: &Value) -> Outcome {
        let mut open = self.0.lock().unwrap();
        let Some(pending) = open.get(&ticket) else {
            return Outcome::Gone;
        };
        if p["container"]["channel_id"] != pending.channel.as_str()
            || p["container"]["message_ts"] != pending.message.as_str()
        {
            return Outcome::Ignored;
        }
        if p["user"]["id"] != pending.actor.as_str() {
            return Outcome::NotTheirs;
        }
        let Some(answer) = pending.question.answer(p, action) else {
            return Outcome::Ignored;
        };
        let pending = open.remove(&ticket).expect("checked above");
        let _ = pending.reply.send(answer.clone());
        Outcome::Answered {
            message: pending.message,
            question: pending.question.question,
            answer,
        }
    }
}

struct Open<'a>(&'a Questions, Uuid);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().remove(&self.1);
    }
}

pub(crate) async fn click(app: &App, p: &Value) -> anyhow::Result<bool> {
    let Some([action]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(false);
    };
    if !action["action_id"]
        .as_str()
        .is_some_and(|id| id.starts_with(PREFIX))
    {
        return Ok(false);
    }
    let ticket = action["block_id"]
        .as_str()
        .and_then(|id| id.split(':').nth(1))
        .and_then(|id| Uuid::parse_str(id).ok());
    let (Some(ticket), Some(user), Some(channel)) = (
        ticket,
        p["user"]["id"].as_str(),
        p["container"]["channel_id"].as_str(),
    ) else {
        return Ok(true);
    };
    let root = p["message"]["thread_ts"].as_str();
    let note = match app.questions.take(ticket, p, action) {
        Outcome::Answered {
            message,
            question,
            answer,
        } => {
            let text = format!("{question}\n\nAnswer: {}", answer.join(", "));
            let shown: String = text.chars().take(3000).collect();
            app.slack
                .update(&json!({"channel":channel,"ts":message,"text":"Answered",
                    "blocks":[{"type":"section","text":{"type":"plain_text","text":shown,"emoji":false}}]}))
                .await;
            None
        }
        Outcome::NotTheirs => Some("Only the person who asked can answer this."),
        Outcome::Gone => {
            Some("This question is no longer waiting. Send your answer as a new message.")
        }
        Outcome::Ignored => None,
    };
    if let Some(note) = note {
        let _ = app.slack.ephemeral(channel, user, root, note).await;
    }
    Ok(true)
}

async fn ask(app: &App, job: &Job, question: Question) -> Result<Value, Failure> {
    if !question.valid() {
        return Ok(json!({"answered":false,"reason":"invalid_question"}));
    }
    worker::authorized(app, job, &[crate::policy::Operation::Deliver])
        .await
        .map_err(crate::policy::audience::failure)?;
    let ticket = Uuid::new_v4();
    let (reply, answer) = oneshot::channel();
    let recipient = question.recipient(&job.actor).map(str::to_owned);
    let failed = json!({"answered":false,"reason":"the question could not be posted"});
    let (actor, channel, message, waiting) = match &recipient {
        None => {
            let body = post(job, question.blocks(ticket));
            let crate::Delivery::Sent(message) = app.slack.plan_post(&body).await else {
                return Ok(failed);
            };
            (job.actor.clone(), job.channel.clone(), message, None)
        }
        Some(to) => {
            if app.slack.member(to).await.is_err()
                || app.slack.channel(&job.channel, Some(to)).await.is_err()
            {
                return Ok(
                    json!({"answered":false,"reason":"that person is not a member of this channel"}),
                );
            }
            let mut blocks = vec![note(&format!(
                "<@{}> is working with me in <#{}> and I have a question for you.",
                job.actor, job.channel
            ))];
            blocks.extend(
                question
                    .blocks(ticket)
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            );
            let Some((channel, message)) = app.slack.direct_prompt(to, &Value::Array(blocks)).await
            else {
                return Ok(failed);
            };
            let body = post(
                job,
                json!([note(&format!(
                    "I sent <@{to}> a private question and I'm waiting for the answer."
                ))]),
            );
            let waiting = match app.slack.plan_post(&body).await {
                crate::Delivery::Sent(ts) => Some(ts),
                _ => None,
            };
            (to.clone(), channel, message, waiting)
        }
    };
    app.questions.0.lock().unwrap().insert(
        ticket,
        Pending {
            actor,
            channel,
            message,
            question,
            reply,
        },
    );
    let _open = Open(&app.questions, ticket);
    worker::progress(worker::ProgressPhase::Waiting);
    let answer = tokio::time::timeout(PATIENCE, answer).await;
    let answered = matches!(answer, Ok(Ok(_)));
    if let (Some(to), Some(ts)) = (&recipient, waiting) {
        let text = if answered {
            format!("<@{to}> answered.")
        } else {
            format!("<@{to}> did not answer in time.")
        };
        app.slack
            .update(
                &json!({"channel":job.channel,"ts":ts,"text":"Private question",
                "blocks":[note(&text)]}),
            )
            .await;
    }
    Ok(match answer {
        Ok(Ok(answer)) if recipient.is_some() => json!({"answered":true,"answer":answer,
            "private":"Do not quote the question or this answer in the thread."}),
        Ok(Ok(answer)) => json!({"answered":true,"answer":answer}),
        _ => json!({"answered":false,"reason":"no answer within an hour"}),
    })
}

fn note(text: &str) -> Value {
    json!({"type":"section","text":{"type":"mrkdwn","text":text}})
}

fn post(job: &Job, blocks: Value) -> Value {
    json!({"channel":job.channel,"thread_ts":job.root,"text":"Hoot has a question",
        "blocks":blocks,"unfurl_links":false,"unfurl_media":false})
}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    name == NAME && raw.trim_start().starts_with('{') && Question::parse(raw).is_some()
}

struct AskTool(Arc<(App, Job)>);

impl Tool for AskTool {
    const NAME: &'static str = NAME;
    type Args = Question;
    type Output = ToolOutput;
    type Error = Failure;
    fn description(&self) -> String {
        DESCRIPTION.to_owned()
    }
    fn parameters(&self) -> Value {
        let mut schema = schemars::schema_for!(Question);
        schema.remove("$schema");
        schema.remove("title");
        schema.insert(
            "examples".into(),
            json!([{"question":"Which accent color?","kind":"buttons","options":["Orange","Teal"]}]),
        );
        schema.to_value()
    }
    async fn call(&self, _: &mut ToolContext, args: Question) -> Result<ToolOutput, Failure> {
        let (app, job) = &*self.0;
        Ok(ToolOutput::text(ask(app, job, args).await?.to_string()))
    }
}

pub(super) fn register(
    builder: rig_agent::AgentBuilder,
    scope: Arc<(App, Job)>,
) -> rig_agent::AgentBuilder {
    builder.tool(AskTool(scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(kind: Kind, options: &[&str]) -> Question {
        Question {
            question: "Which?".into(),
            kind,
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            private: false,
            to: None,
        }
    }

    fn open(questions: &Questions, question: Question) -> (Uuid, oneshot::Receiver<Vec<String>>) {
        let ticket = Uuid::new_v4();
        let (reply, answer) = oneshot::channel();
        questions.0.lock().unwrap().insert(
            ticket,
            Pending {
                actor: "U1".into(),
                channel: "C1".into(),
                message: "1.000001".into(),
                question,
                reply,
            },
        );
        (ticket, answer)
    }

    fn click_by(user: &str) -> Value {
        json!({"user":{"id":user},
            "container":{"channel_id":"C1","message_ts":"1.000001"}})
    }

    #[test]
    fn only_the_requester_answers_and_only_once() {
        let questions = Questions::default();
        let (ticket, mut answer) = open(&questions, question(Kind::Buttons, &["Teal", "Orange"]));
        let pick = json!({"action_id":"hoot_ask_pick:1","value":"1"});
        assert!(matches!(
            questions.take(ticket, &click_by("U2"), &pick),
            Outcome::NotTheirs
        ));
        assert!(matches!(
            questions.take(ticket, &click_by("U1"), &pick),
            Outcome::Answered { .. }
        ));
        assert_eq!(answer.try_recv().unwrap(), ["Orange"]);
        assert!(matches!(
            questions.take(ticket, &click_by("U1"), &pick),
            Outcome::Gone
        ));
    }

    #[test]
    fn checkboxes_are_sent_together_and_typing_always_works() {
        let boxes = question(Kind::Checkboxes, &["Tests", "Docs", "Lint"]);
        let mut p = click_by("U1");
        p["state"]["values"]["any"][PICK]["selected_options"] =
            json!([{"value":"0"},{"value":"2"}]);
        assert_eq!(
            boxes.answer(&p, &json!({"action_id":PICK})),
            None,
            "ticking a box is not an answer"
        );
        assert_eq!(
            boxes.answer(&p, &json!({"action_id":SEND})).unwrap(),
            ["Tests", "Lint"]
        );
        assert_eq!(
            boxes
                .answer(&p, &json!({"action_id":TEXT,"value":" only types "}))
                .unwrap(),
            ["only types"]
        );
    }

    #[test]
    fn a_named_or_private_question_goes_to_one_person() {
        let ask = |raw: &str| Question::parse(raw).unwrap();
        let open = ask(r#"{"question":"Q","kind":"text"}"#);
        let private = ask(r#"{"question":"Q","kind":"text","private":true}"#);
        let named = ask(r#"{"question":"Q","kind":"text","to":"U9"}"#);
        assert_eq!(open.recipient("U1"), None);
        assert_eq!(private.recipient("U1"), Some("U1"));
        assert_eq!(named.recipient("U1"), Some("U9"));
    }

    #[test]
    fn pickers_return_what_was_picked() {
        let pick = |kind, action: Value| question(kind, &[]).answer(&Value::Null, &action);
        assert_eq!(
            pick(
                Kind::Date,
                json!({"action_id":PICK,"selected_date":"2026-01-31"})
            )
            .unwrap(),
            ["2026-01-31"]
        );
        assert_eq!(
            pick(
                Kind::Time,
                json!({"action_id":PICK,"selected_time":"14:30"})
            )
            .unwrap(),
            ["14:30"]
        );
        assert_eq!(
            pick(
                Kind::Datetime,
                json!({"action_id":PICK,"selected_date_time":0})
            )
            .unwrap(),
            ["1970-01-01T00:00:00+00:00"]
        );
        assert_eq!(
            pick(Kind::Person, json!({"action_id":PICK,"selected_user":"U7"})).unwrap(),
            ["U7"]
        );
        assert!(!question(Kind::Radio, &[]).valid());
    }

    #[test]
    fn each_kind_takes_only_the_options_slack_can_show() {
        assert!(question(Kind::Text, &[]).valid());
        assert!(!question(Kind::Text, &["a"]).valid());
        assert!(!question(Kind::Buttons, &["a", "b", "c", "d", "e", "f"]).valid());
        assert!(!question(Kind::Select, &[]).valid());
        assert!(valid(
            NAME,
            r#"{"question":"Q","kind":"select","options":["a"]}"#
        ));
    }
}
