//! Slack Web API adapter. Slack owns the identities and channel membership.
//! The application policy decides what a verified participant may do.
use std::{
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Channel, Config, Delivery, EditDelivery, FileError, FileTarget, Job, Member, Slack, VisualPost,
};

pub mod handoff;
mod markdown;
pub(crate) mod members;
mod thread;
pub(crate) use thread::Quoted;
pub use thread::Thread;
pub(crate) mod http;
mod ingress;
#[cfg(test)]
pub(crate) use ingress::commit;
#[cfg(test)]
pub(crate) use ingress::send_invitation;
pub use ingress::{invitations, run};

#[cfg(test)]
pub(crate) mod tests;

const API: &str = "https://slack.com/api";
const MAX_PAGES: usize = 100;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
static WARN_WORKING_SCOPE: Once = Once::new();

pub struct Client {
    http: reqwest::Client,
    config: Arc<Config>,
    working_scope_missing: AtomicBool,
    working_reaction_used: AtomicBool,
    plain_plan_blocks: AtomicBool,
    members: members::Members,
    #[cfg(test)]
    test_api: Option<String>,
}

pub fn new(http: reqwest::Client, config: Arc<Config>) -> Client {
    Client {
        http,
        config,
        working_scope_missing: AtomicBool::new(false),
        working_reaction_used: AtomicBool::new(false),
        plain_plan_blocks: AtomicBool::new(false),
        members: members::Members::default(),
        #[cfg(test)]
        test_api: None,
    }
}

pub(crate) fn valid_id(id: &str, prefixes: &str) -> bool {
    (2..=32).contains(&id.len())
        && id.starts_with(|c| prefixes.contains(c))
        && id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn private_message(m: &Value) -> bool {
    m["is_ephemeral"] == true
        || m["is_private"] == true
        || m["response_type"] == "ephemeral"
        || m.get("channel_type").is_some_and(|s| s != "channel")
}

pub(crate) fn timestamp(ts: &str) -> bool {
    ts.split_once('.').is_some_and(|(seconds, micros)| {
        (1..=12).contains(&seconds.len())
            && micros.len() == 6
            && seconds
                .bytes()
                .chain(micros.bytes())
                .all(|b| b.is_ascii_digit())
    })
}

async fn request(builder: RequestBuilder) -> Result<(StatusCode, Value)> {
    // Never carry a Slack error body, request URL, or bearer token into an error.
    let response = builder
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|_| anyhow!("Slack unavailable"))?;
    response_data(response).await
}

async fn response_data(mut response: reqwest::Response) -> Result<(StatusCode, Value)> {
    let status = response.status();
    if !status.is_success() {
        return Ok((status, Value::Null));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Slack response interrupted"))?
    {
        ensure!(
            bytes.len() + chunk.len() <= MAX_RESPONSE,
            "Slack response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid Slack response"))?;
    Ok((status, value))
}

async fn lookup(builder: RequestBuilder) -> Result<Value> {
    let data = crate::providers::retry::read("slack", builder, MAX_RESPONSE).await?;
    ensure!(data["ok"] == true, "Slack verification failed");
    Ok(data)
}

async fn read(builder: RequestBuilder) -> Result<Value> {
    let (status, value) = request(builder).await?;
    ensure!(
        status.is_success() && value["ok"] == true,
        "Slack verification failed"
    );
    Ok(value)
}

fn parse_member(user: &Value, team: &str, id: &str) -> Result<Member> {
    ensure!(
        user["id"] == id && user["team_id"] == team,
        "Slack member identity mismatch"
    );
    let eligible = id != "USLACKBOT"
        && user["deleted"] == false
        && user["is_bot"] == false
        && user["is_restricted"] == false
        && user["is_ultra_restricted"] == false
        && user["is_app_user"] != true
        && user["is_stranger"] != true
        && user["profile"]["bot_id"].is_null()
        && user["profile"]["team"].as_str().is_none_or(|t| t == team);
    let name = [
        &user["profile"]["display_name"],
        &user["real_name"],
        &user["name"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
    .unwrap_or(id);
    Ok(Member {
        id: id.into(),
        team_id: team.into(),
        name: name.chars().take(100).collect(),
        eligible,
        admin: eligible
            && (user["is_owner"] == true
                || user["is_primary_owner"] == true
                || user["is_admin"] == true),
    })
}

fn installed_bot(bot: &Value, id: &str, user: &str, app: &str) -> bool {
    bot["id"] == id && bot["app_id"] == app && bot["deleted"] == false && bot["user_id"] == user
}

fn parse_channel(channel: &Value, team: &str) -> Option<Channel> {
    let id = channel["id"].as_str()?;
    let name = channel["name"].as_str()?;
    if !valid_id(id, "C")
        || name.is_empty()
        || channel["is_channel"] != true
        || channel["is_member"] == false
        || channel["is_archived"] != false
        || channel["is_frozen"] == true
        || channel["is_private"] != false
        || channel["is_shared"] != false
        || channel["is_ext_shared"] != false
        || channel["is_org_shared"] != false
        || channel["is_pending_ext_shared"] == true
        || channel["context_team_id"]
            .as_str()
            .is_some_and(|t| t != team)
        || channel["shared_team_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|t| t != team))
        || channel["pending_connected_team_ids"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
        || channel["pending_shared"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
    {
        return None;
    }
    Some(Channel {
        id: id.into(),
        name: name.into(),
    })
}

pub(crate) fn citation(url: &str, source: &[crate::Grant]) -> Option<String> {
    if let Some(link) =
        markdown::citation(url).or_else(|| crate::broker::Registry::bundled().citation(url))
    {
        return Some(link);
    }
    let label = crate::broker::scoped::citation(url, source)?;
    Some(format!("<{}|{label}>", url.replace('&', "&amp;")))
}

/// Why a reply cannot be posted, as a stable log reason.
fn unpostable(actor: &str, channel: &str, root: &str, text: &str) -> Option<&'static str> {
    if !valid_id(actor, "UWB") {
        Some("invalid_actor")
    } else if !valid_id(channel, "C") {
        Some("invalid_channel")
    } else if !timestamp(root) {
        Some("invalid_thread")
    } else if text.trim().is_empty() {
        Some("empty_reply")
    } else if text.chars().count() > 12_000 {
        Some("reply_too_long")
    } else {
        None
    }
}

// Only a leading, fixed opt-in can request the verified speaker. The
// model never supplies an ID, and Markdown still escapes all Slack markup.
fn address(text: &str) -> (bool, &str) {
    match text
        .strip_prefix("@requester")
        .and_then(|s| s.strip_prefix(char::is_whitespace))
    {
        Some(body) if !body.trim().is_empty() => (true, body.trim_start()),
        _ => (false, text),
    }
}

fn sections(
    text: &str,
    actor: &str,
    channel: &str,
    source: &[crate::Grant],
    dashboard: &str,
) -> Vec<String> {
    let (mention, body) = address(text);
    let mut parts = markdown::sections(body, Some((source, dashboard)));
    if mention && valid_id(actor, "UW") && !parts.is_empty() {
        parts.insert(0, format!("<@{actor}>"));
    }
    // Attribute receipts without generating an extra user notification.
    for part in &mut parts {
        *part = part.replace(
            &format!("Note saved for #{channel} by @{actor} at "),
            &format!("Note saved for <#{channel}> by `@{actor}` at "),
        );
    }
    parts
}

pub(crate) fn multipart(job: &Job, text: &str, dashboard: &str) -> Option<Vec<Vec<String>>> {
    if text.starts_with("Proposed action\n") || text.starts_with("Note saved: ") {
        return None;
    }
    let sections = sections(
        text,
        &job.actor,
        &job.channel,
        job.pinned_grants(),
        dashboard,
    );
    (sections.len() > 4 || text.chars().count() > 12_000)
        .then(|| sections.chunks(4).map(|s| s.to_vec()).collect())
}

fn section(part: &str) -> Value {
    json!({"type":"section","expand":true,"text":{"type":"mrkdwn","verbatim":true,"text":part}})
}

fn part_message(job: &Job, sections: &[String]) -> Option<Value> {
    if sections.is_empty()
        || sections.len() > 4
        || unpostable(&job.actor, &job.channel, &job.root, &sections[0]).is_some()
    {
        return None;
    }
    let mut blocks: Vec<_> = sections.iter().map(|part| section(part)).collect();
    blocks[0]["block_id"] = json!(format!("hoot:{}", job.part_id.unwrap_or(job.id)));
    Some(
        json!({"channel":job.channel,"thread_ts":job.root,"blocks":blocks,
        "unfurl_links":false,"unfurl_media":false,"reply_broadcast":false}),
    )
}

fn reply(
    id: Uuid,
    actor: &str,
    channel: &str,
    root: &str,
    text: &str,
    source: &[crate::Grant],
    dashboard: &str,
) -> Option<Value> {
    if unpostable(actor, channel, root, text).is_some() {
        return None;
    }
    let mut blocks = Vec::new();
    // Show the exact proposed payload, including literal Markdown punctuation.
    let literal = text.starts_with("Proposed action\n") || text.starts_with("Note saved: ");
    if literal {
        for chars in text.chars().collect::<Vec<_>>().chunks(3000) {
            let part: String = chars.iter().collect();
            blocks.push(
                json!({"type":"section","expand":true,"text":{"type":"plain_text","text":part}}),
            );
        }
    } else {
        blocks.extend(
            sections(text, actor, channel, source, dashboard)
                .iter()
                .map(|s| section(s)),
        );
    }
    blocks.first_mut()?["block_id"] = json!(format!("hoot:{id}"));
    Some(json!({
        "channel": channel, "thread_ts":root, "blocks":blocks,
        "unfurl_links":false, "unfurl_media":false, "reply_broadcast":false
    }))
}

/// A verified publication receipt may link only to a canonical GitHub PR.
fn pull_request_link(link: &str) -> Option<String> {
    let (repository, number) = link
        .strip_prefix("https://github.com/")?
        .split_once("/pull/")?;
    (crate::repositories::valid_repository(repository)
        && number.bytes().all(|b| b.is_ascii_digit())
        && number.parse::<u64>().is_ok_and(|n| n > 0))
    .then(|| format!("<{link}|PR #{number}>"))
}

pub(crate) fn proposal_update(
    job: &Job,
    ts: &str,
    outcome: Option<&crate::actions::Outcome>,
    authorized: bool,
) -> Result<Value> {
    use crate::actions::Outcome::*;
    ensure!(
        timestamp(ts)
            && ts != job.root
            && valid_id(&job.channel, "C")
            && valid_id(&job.actor, "UW"),
        "invalid proposal target"
    );
    let actor = format!("`@{}`", job.actor);
    let mut title = None;
    let mut headline = match outcome {
        None => "⏳ Applying change…".into(),
        Some(Expired) => "Approval expired. Ask again to request a new approval.".into(),
        Some(Cancelled) if !authorized => "Cancelled".into(),
        Some(Cancelled) => format!("Cancelled by {actor}"),
        Some(Changed) => "Access or the proposal changed. Request a fresh proposal.".into(),
        Some(Mismatch) => "This no longer matches the action you approved, so nothing was changed. Request a fresh proposal.".into(),
        Some(Failed) => "Could not apply this change.".into(),
        Some(Unknown) => "The outcome could not be verified. I won’t retry this change.".into(),
        Some(Scheduled { at }) => format!(
            "✅ Scheduled in this thread for {}",
            at.format("%Y-%m-%d %H:%M:%S UTC")
        ),
        Some(BehaviorConfigured { summary }) if authorized => format!("✅ {summary}"),
        Some(Configured | BehaviorConfigured { .. }) => "✅ Settings updated".into(),
        Some(Started) => "✅ Started".into(),
        Some(Succeeded { .. }) if !authorized => "✅ Change applied".into(),
        Some(Succeeded {
            label,
            title: approved,
            identifier,
            link,
        }) => {
            let label = label
                .as_deref()
                .filter(|s| {
                    !s.trim().is_empty()
                        && s.len() <= 80
                        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')
                })
                .unwrap_or("Change applied");
            title = approved.as_deref();
            let mut result = format!("✅ {label}");
            if let Some(url) = link
                && let Some(citation) = if label == "Pull request opened" {
                    pull_request_link(url)
                } else {
                    citation(url, job.pinned_grants())
                }
            {
                result.push(' ');
                if let Some(id) = identifier
                    && url.rsplit('/').next() == Some(id)
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    result.push_str(&format!("<{url}|{id}>"));
                } else {
                    result.push_str(&citation);
                }
            }
            result
        }
    };
    if authorized && !matches!(outcome, None | Some(Cancelled | Expired)) {
        headline.push_str(&format!("\nApproved by {actor}"));
    }
    let mut blocks =
        vec![json!({"type":"section","text":{"type":"mrkdwn","text":headline,"verbatim":true}})];
    if let Some(title) = title {
        blocks.push(
            json!({"type":"section","text":{"type":"plain_text","text":title,"emoji":false}}),
        );
        headline.push('\n');
        headline.push_str(&markdown::escaped(title));
    }
    Ok(
        json!({"channel":job.channel,"ts":ts,"text":headline,"blocks":blocks,"parse":"none","unfurl_links":false,"unfurl_media":false}),
    )
}

// Buttons come only from persisted proposals. Model output cannot create controls.
pub(crate) fn append_result(body: &mut Value, text: &str, job: &Job) {
    let blocks = body["blocks"].as_array_mut().unwrap();
    for part in markdown::sections(address(text).1, None)
        .into_iter()
        .take(44)
    {
        blocks.push(json!({"type":"section","text":{"type":"mrkdwn","text":part,"verbatim":true}}));
    }
    if let Some(p) = &job.proposal {
        add_controls(body, job.id, p);
    }
}

fn add_controls(body: &mut Value, id: Uuid, proposal: &Value) {
    let label = match &proposal["action"] {
        a if a.get("ProposePr").is_some() => "Open pull request",
        a if a.get("Create").is_some() => "Create issue",
        a if a.get("Comment").is_some() => "Post comment",
        a if a.get("Status").is_some() => "Update status",
        a if a.get("Follow").is_some() => "Follow issue",
        a if a.get("Manage").is_some() => "Disconnect",
        _ => "Approve",
    };
    body["blocks"].as_array_mut().expect("reply blocks").push(json!({
        "type":"actions","block_id":format!("proposal:{id}"),
        "elements":[
            {"type":"button","action_id":"hoot_confirm","value":id,"style":"primary","text":{"type":"plain_text","text":label}},
            {"type":"button","action_id":"hoot_cancel","value":id,"text":{"type":"plain_text","text":"Cancel"}}
        ]
    }));
}

/// One threaded message: caption, the private PNG as an
/// image block with alt text, the version and two buttons that carry only the
/// opaque handle. No field can hold markup or a URL.
pub(crate) fn visual_message(
    id: Uuid,
    actor: &str,
    channel: &str,
    root: &str,
    v: &VisualPost,
) -> Option<Value> {
    let plain = |text: &str, max: usize| {
        !text.trim().is_empty()
            && text.chars().count() <= max
            && !text.contains(['<', '>'])
            && !text.contains("://")
            && !text.chars().any(char::is_control)
    };
    if !valid_id(actor, "UW")
        || !valid_id(channel, "C")
        || !timestamp(root)
        || !valid_id(&v.file_id, "F")
        || !crate::visuals::valid_handle(&v.handle)
        || !(1..=crate::visuals::MAX_VERSIONS).contains(&v.version)
        || !plain(&v.title, 80)
        || !plain(&v.caption, 200)
        || !plain(&v.alt_text, 1000)
    {
        return None;
    }
    let (mention, body) = address(&v.caption);
    let mut caption = markdown::sections(body, None).join(" ");
    if mention {
        caption.insert_str(0, &format!("<@{actor}> "));
    }
    let regenerate = json!({"type":"button","action_id":crate::visuals::REGENERATE,"value":v.handle,
        "text":{"type":"plain_text","text":"Regenerate"}});
    // A generated image has no HTML source, and each regenerate is paid.
    let (origin, buttons) = if v.generated {
        (
            "Generated image · Regenerate makes a new paid request",
            json!([regenerate]),
        )
    } else {
        (
            "PNG rendered from static HTML",
            json!([
                {"type":"button","action_id":crate::visuals::DOWNLOAD,"value":v.handle,
                 "text":{"type":"plain_text","text":"Download HTML"}},
                regenerate
            ]),
        )
    };
    Some(json!({
        "channel": channel, "thread_ts": root,
        "text": format!("{} (version {})", v.title, v.version),
        "blocks": [
            {"type":"section","block_id":format!("hoot:{id}"),
             "text":{"type":"mrkdwn","verbatim":true,"text":caption}},
            {"type":"image","slack_file":{"id":v.file_id},"alt_text":v.alt_text,
             "title":{"type":"plain_text","text":v.title}},
            {"type":"context","elements":[{"type":"plain_text",
             "text":format!("Version {} · {origin}", v.version)}]},
            {"type":"actions","block_id":crate::visuals::BLOCK,"elements":buttons}
        ],
        "unfurl_links":false, "unfurl_media":false, "reply_broadcast":false
    }))
}

/// Map a Slack files.* or conversations.open response without its body.
fn file_result(status: StatusCode, data: Value) -> Result<Value, FileError> {
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(FileError::Retry);
    }
    if !status.is_success() {
        return Err(FileError::Failed);
    }
    if data["ok"] == true {
        return Ok(data);
    }
    Err(match data["error"].as_str() {
        Some(
            "missing_scope" | "not_allowed_token_type" | "no_permission" | "restricted_action",
        ) => FileError::MissingScope,
        Some("ratelimited" | "rate_limited") => FileError::Retry,
        _ => FileError::Failed,
    })
}

// Slack returns message_ts without a channel for chat.postEphemeral.
// Only use that receipt for this recipient's approval, never chat.update.
fn private_delivery(status: StatusCode, data: &Value, channel: &str) -> Delivery {
    if status.is_success() && data["ok"] == true {
        return match data["message_ts"].as_str().filter(|s| timestamp(s)) {
            Some(ts) => Delivery::Sent(ts.into()),
            None => Delivery::Uncertain,
        };
    }
    delivery(status, data, channel)
}

pub(crate) fn response_hook(raw: &str) -> bool {
    raw.len() <= 2048
        && url::Url::parse(raw).is_ok_and(|url| {
            url.origin().ascii_serialization() == "https://hooks.slack.com"
                && url.username().is_empty()
                && url.password().is_none()
                && url.path().starts_with("/actions/")
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

fn delivery(status: StatusCode, data: &Value, channel: &str) -> Delivery {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Delivery::Retry;
    }
    if !status.is_success() {
        return Delivery::Uncertain;
    }
    if data["ok"] == false {
        return match data["error"].as_str() {
            Some("ratelimited" | "rate_limited") => Delivery::Retry,
            Some(
                "not_in_channel" | "channel_not_found" | "is_archived" | "invalid_auth"
                | "token_revoked" | "missing_scope" | "invalid_blocks" | "thread_not_found"
                | "msg_too_long" | "account_inactive" | "no_permission",
            ) => Delivery::Rejected,
            _ => Delivery::Uncertain,
        };
    }
    match data["ts"].as_str() {
        Some(ts) if data["ok"] == true && data["channel"] == channel && timestamp(ts) => {
            Delivery::Sent(ts.to_owned())
        }
        _ => Delivery::Uncertain,
    }
}

impl Client {
    fn api(&self) -> &str {
        #[cfg(test)]
        if let Some(api) = &self.test_api {
            return api;
        }
        API
    }

    async fn replace_ephemeral(
        &self,
        url: &str,
        body: &Value,
    ) -> reqwest::Result<reqwest::Response> {
        #[cfg(test)]
        let url = self
            .test_api
            .as_ref()
            .map_or_else(|| url.to_owned(), |api| format!("{api}/actions/replace"));
        let replacement = json!({"replace_original":true,"response_type":"ephemeral","text":body["text"],"blocks":body["blocks"],"unfurl_links":false,"unfurl_media":false});
        self.http
            .post(url)
            .json(&replacement)
            .timeout(Duration::from_secs(5))
            .send()
            .await
    }

    fn api_post(&self, method: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/{method}", self.api()))
            .bearer_auth(&self.config.bot_token)
    }

    async fn files_call(&self, builder: RequestBuilder) -> Result<Value, FileError> {
        let (status, data) = request(builder).await.map_err(|_| FileError::Retry)?;
        file_result(status, data)
    }

    fn upload_host(&self, url: &url::Url) -> bool {
        #[cfg(test)]
        if let Some(api) = &self.test_api {
            return url.as_str().starts_with(&format!("{api}/upload/"));
        }
        url.origin().ascii_serialization() == "https://files.slack.com"
            && url.path().starts_with("/upload/")
    }

    /// Slack's external upload: ticket, bytes, then completion. Without a
    /// channel the file stays private to the bot until a post references it.
    async fn put_file(
        &self,
        name: &str,
        title: &str,
        data: Vec<u8>,
        target: Option<(&str, Option<&str>)>,
    ) -> Result<String, FileError> {
        let id = self.upload_bytes(name, data).await?;
        self.complete_upload(&id, title, target).await?;
        Ok(id)
    }

    async fn upload_bytes(&self, name: &str, data: Vec<u8>) -> Result<String, FileError> {
        let ticket = self
            .files_call(
                self.api_post("files.getUploadURLExternal")
                    .form(&[("filename", name), ("length", &data.len().to_string())]),
            )
            .await?;
        let url = ticket["upload_url"]
            .as_str()
            .and_then(|u| url::Url::parse(u).ok())
            .filter(|u| self.upload_host(u))
            .ok_or(FileError::Failed)?;
        let id = ticket["file_id"]
            .as_str()
            .filter(|id| valid_id(id, "F"))
            .ok_or(FileError::Failed)?
            .to_owned();
        let sent = self
            .http
            .post(url)
            .header("Content-Type", "application/octet-stream")
            .timeout(Duration::from_secs(20 + 2 * (data.len() as u64 >> 20)))
            .body(data)
            .send()
            .await
            .map_err(|_| FileError::Retry)?;
        if sent.status() == StatusCode::TOO_MANY_REQUESTS || sent.status().is_server_error() {
            return Err(FileError::Retry);
        }
        if !sent.status().is_success() {
            return Err(FileError::Failed);
        }
        Ok(id)
    }

    async fn complete_upload(
        &self,
        id: &str,
        title: &str,
        target: Option<(&str, Option<&str>)>,
    ) -> Result<(), FileError> {
        let mut body = json!({"files":[{"id":id,"title":title}]});
        if let Some((channel, thread)) = target {
            body["channel_id"] = json!(channel);
            if let Some(thread) = thread {
                body["thread_ts"] = json!(thread);
            }
        }
        // A timeout, malformed success or 5xx may hide a successful share.
        // Never repeat completion. Check the original ticket in its thread.
        if let Ok((status, reply)) =
            request(self.api_post("files.completeUploadExternal").json(&body)).await
        {
            if status == StatusCode::TOO_MANY_REQUESTS
                || (status.is_success() && reply["ok"] == false)
            {
                return file_result(status, reply).map(|_| ());
            }
            if status.is_success() && reply["ok"] == true && reply["files"][0]["id"] == id {
                return Ok(());
            }
        }
        if let Some((channel, Some(root))) = target
            && let Ok(info) = self
                .files_call(self.get("files.info").query(&[("file", id)]))
                .await
            && info["file"]["id"] == id
            && info["file"]["shares"]["public"][channel]
                .as_array()
                .is_some_and(|shares| shares.iter().any(|share| share["thread_ts"] == root))
        {
            return Ok(());
        }
        Err(FileError::Failed)
    }

    fn get(&self, method: &str) -> RequestBuilder {
        self.http
            .get(format!("{}/{method}", self.api()))
            .bearer_auth(&self.config.bot_token)
    }

    async fn add_owl(&self, channel: &str, ts: &str) -> Result<bool> {
        let req = self
            .http
            .post(format!("{}/reactions.add", self.api()))
            .bearer_auth(&self.config.bot_token)
            .json(&json!({"channel":channel,"timestamp":ts,"name":"owl"}));
        let (status, data) = request(req).await?;
        // Slack deduplicates a bot's reaction if we recover a read lease.
        ensure!(
            status.is_success() && (data["ok"] == true || data["error"] == "already_reacted"),
            "Slack reaction unavailable"
        );
        Ok(data["ok"] == true)
    }

    async fn pages(
        &self,
        method: &str,
        params: &[(&str, &str)],
        mut visit: impl FnMut(&Value) -> Result<bool>,
    ) -> Result<()> {
        let mut cursor = String::new();
        let deadline = crate::policy::audience::deadline()
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(12));
        for _ in 0..MAX_PAGES {
            let mut req = self.get(method).query(params).query(&[("limit", "200")]);
            if !cursor.is_empty() {
                req = req.query(&[("cursor", cursor.as_str())]);
            }
            let page = tokio::time::timeout_at(deadline, lookup(req)).await??;
            if visit(&page)? {
                return Ok(());
            }
            cursor = page["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if cursor.is_empty() {
                return Ok(());
            }
        }
        bail!("Slack pagination limit reached")
    }
}

/// The Slack plan block is not enabled in every installation. Fall back only
/// after an explicit valid Slack response rejected that block, never on timeout.
fn plain_plan(body: &Value) -> Value {
    let mut fallback = body.clone();
    let plan = &body["blocks"][0];
    if plan["type"] != "plan" {
        return fallback;
    }
    let mut text = plan["title"].as_str().unwrap_or("Work progress").to_owned();
    for task in plan["tasks"].as_array().into_iter().flatten() {
        let state = match task["status"].as_str() {
            Some("complete") => "✓",
            Some("in_progress") => "›",
            Some("error") => "!",
            _ => "○",
        };
        if let Some(title) = task["title"].as_str() {
            text.push_str(&format!("\n{state} {title}"));
        }
    }
    fallback["blocks"][0] =
        json!({"type":"section","text":{"type":"plain_text","text":text,"emoji":false}});
    fallback
}

impl Client {
    async fn working_reaction(&self, job: &Job, add: bool) -> Result<()> {
        let (method, harmless) = if add {
            ("reactions.add", "already_reacted")
        } else {
            ("reactions.remove", "no_reaction")
        };
        let (status, result) = request(self.api_post(method).json(&json!({
            "channel": job.channel,
            "timestamp": job.root,
            "name": "eyes"
        })))
        .await?;
        ensure!(
            status.is_success() && (result["ok"] == true || result["error"] == harmless),
            "Slack working reaction unavailable"
        );
        Ok(())
    }

    async fn native_working_available(&self, job: &Job, state: &str) {
        self.working_scope_missing.store(false, Ordering::Relaxed);
        if state != "processing" && self.working_reaction_used.load(Ordering::Relaxed) {
            // Consider a bot reinstalled while a request is in flight. Any
            // fallback reaction on this root still needs to be cleared.
            let _ = self.working_reaction(job, false).await;
        }
    }

    async fn session_status(&self, job: &Job, state: &str, fallback: &str) -> Result<()> {
        ensure!(
            job.team_id == self.config.team_id && job.generation == self.config.generation,
            "stale Slack installation"
        );
        ensure!(
            valid_id(&job.channel, "C") && timestamp(&job.root) && valid_id(&job.actor, "UW"),
            "invalid status target"
        );
        let req = self
            .http
            .post(format!("{}/agents.sessions.setStatus", self.api()))
            .bearer_auth(&self.config.bot_token)
            .json(&json!({
                "channel_id": job.channel,
                "thread_ts": job.root,
                "status": state,
                "initiator_user_id": job.actor
            }));
        let fallback_required = match request(req).await {
            Ok((status, data)) if status.is_success() && data["ok"] == true => {
                // A missing Stop subscription keeps the noninteractive native
                // indicator. Do not send a duplicate legacy status.
                self.native_working_available(job, state).await;
                return Ok(());
            }
            Ok((status, data)) => {
                let reason = if status == StatusCode::NOT_FOUND {
                    Some("endpoint_not_found")
                } else {
                    match data["error"].as_str() {
                        Some("unknown_method" | "method_not_found") => Some("endpoint_not_found"),
                        Some("deprecated_endpoint" | "method_deprecated") => {
                            Some("endpoint_deprecated")
                        }
                        Some("feature_disabled") => Some("feature_disabled"),
                        Some("missing_scope" | "not_allowed_token_type") => {
                            Some("native_capability_unavailable")
                        }
                        Some("invalid_arguments") => Some("native_arguments_rejected"),
                        _ => None,
                    }
                };
                tracing::debug!(
                    event = "slack.status",
                    outcome = if reason.is_some() {
                        "fallback"
                    } else {
                        "rejected"
                    },
                    reason = reason.unwrap_or("native_not_confirmed"),
                    status = status.as_u16(),
                    "Slack native working status not applied"
                );
                reason.is_some()
            }
            Err(_) => {
                tracing::debug!(
                    event = "slack.status",
                    outcome = "unavailable",
                    reason = "native_transport_unconfirmed",
                    "Slack native status transport unavailable"
                );
                false
            }
        };
        if !fallback_required {
            anyhow::bail!("session status unavailable");
        }
        let legacy = self
            .http
            .post(format!("{}/assistant.threads.setStatus", self.api()))
            .bearer_auth(&self.config.bot_token)
            .json(&json!({
                "channel_id": job.channel,
                "thread_ts": job.root,
                "status": fallback
            }));
        let (status, data) = request(legacy).await?;
        if status.is_success() && data["ok"] == true {
            self.native_working_available(job, state).await;
            return Ok(());
        }
        // Expose no task text, actor or credentials. Do not post a fallback
        // after an ambiguous response or a channel permission error.
        let error = data["error"].as_str().unwrap_or_default();
        let scope_missing = status.is_success() && error == "missing_scope";
        if scope_missing {
            self.working_scope_missing.store(true, Ordering::Relaxed);
            WARN_WORKING_SCOPE.call_once(|| {
                tracing::warn!(
                    event = "slack.status",
                    outcome = "fallback",
                    reason = "missing_scope",
                    "Slack denied the working indicator scope; check Slack app permissions and reinstall"
                );
            });
        }
        ensure!(
            status == StatusCode::NOT_FOUND
                || (status.is_success()
                    && matches!(
                        error,
                        "missing_scope"
                            | "not_allowed_token_type"
                            | "unknown_method"
                            | "method_not_found"
                            | "deprecated_endpoint"
                            | "method_deprecated"
                            | "feature_disabled"
                    )),
            "Slack session status unavailable"
        );
        let add = state == "processing";
        if add {
            self.working_reaction_used.store(true, Ordering::Relaxed);
        }
        self.working_reaction(job, add).await
    }
}

#[async_trait::async_trait]
impl Slack for Client {
    async fn thread(&self, job: &Job) -> Option<Thread> {
        self.read_thread(job, false).await
    }
    async fn expanded_thread(&self, job: &Job) -> Option<Thread> {
        self.read_thread(job, true).await
    }
    async fn paws_notice(&self, user: &str, text: &str) -> Delivery {
        if !valid_id(user, "UW") {
            return Delivery::Rejected;
        }
        let open = self
            .api_post("conversations.open")
            .json(&json!({"users":user}));
        let Ok(data) = read(open).await else {
            return Delivery::Rejected;
        };
        let channel = data["channel"]["id"].as_str().unwrap_or_default();
        if !valid_id(channel, "D") {
            return Delivery::Rejected;
        }
        let send = self.api_post("chat.postMessage").json(&json!({
            "channel":channel,"text":text,"mrkdwn":false,"parse":"none",
            "unfurl_links":false,"unfurl_media":false
        }));
        match request(send).await {
            Ok((status, response)) => delivery(status, &response, channel),
            Err(_) => Delivery::Uncertain,
        }
    }
    async fn waiting_line(&self, job: &Job, ts: Option<&str>, text: &str) -> Option<String> {
        if job.team_id != self.config.team_id
            || job.generation != self.config.generation
            || !valid_id(&job.channel, "C")
            || !timestamp(&job.root)
        {
            return None;
        }
        let mut body =
            json!({"channel":job.channel,"text":text,"unfurl_links":false,"unfurl_media":false});
        let method = match ts {
            Some(ts) => {
                body["ts"] = json!(ts);
                "chat.update"
            }
            None => {
                body["thread_ts"] = json!(job.root);
                "chat.postMessage"
            }
        };
        let (status, data) = request(self.api_post(method).json(&body)).await.ok()?;
        match delivery(status, &data, &job.channel) {
            Delivery::Sent(ts) => Some(ts),
            _ => None,
        }
    }
    async fn personal_reply(&self, channel: &str, text: &str) -> Result<()> {
        ensure!(valid_id(channel, "D"), "invalid direct message");
        let body = json!({"channel":channel,"text":text,"mrkdwn":false,"parse":"none","unfurl_links":false,"unfurl_media":false});
        let (_, data) = request(
            self.http
                .post(format!("{}/chat.postMessage", self.api()))
                .bearer_auth(&self.config.bot_token)
                .json(&body),
        )
        .await?;
        ensure!(
            data["ok"] == true && data["channel"] == channel,
            "direct message failed"
        );
        Ok(())
    }

    async fn invite(&self, channel: &str, url: &str) -> Result<()> {
        let body = json!({"channel":channel,"text":format!("Hi, I'm Hoot. A Hoot admin can <{url}|set up this channel>. I'll stay quiet until then."),"unfurl_links":false,"unfurl_media":false});
        let req = self
            .http
            .post(format!("{}/chat.postMessage", self.api()))
            .bearer_auth(&self.config.bot_token)
            .json(&body);
        let (_, data) = request(req).await?;
        ensure!(
            data["ok"] == true && data["channel"] == channel,
            "setup message failed"
        );
        Ok(())
    }
    async fn recent(&self, channel: &str, query: &str) -> Result<Value> {
        let data = lookup(
            self.get("conversations.history")
                .query(&[("channel", channel), ("limit", "100")]),
        )
        .await?;
        let query = query.to_lowercase();
        let mut messages = Vec::new();
        for m in data["messages"]
            .as_array()
            .context("missing history")?
            .iter()
            .take(100)
        {
            let Some(ts) = m["ts"].as_str() else {
                continue;
            };
            // Posts from other apps count too. Alerts often have their text
            // in blocks or attachments only.
            let app = m["bot_id"].as_str();
            let (kind, author, text) = match app {
                Some(id) => ("app", Some(id), thread::root_text(m)),
                None => (
                    "user",
                    m["user"].as_str(),
                    m["text"].as_str().unwrap_or_default().to_owned(),
                ),
            };
            let Some(author) = author.filter(|id| valid_id(id, "UWB")) else {
                continue;
            };
            if !private_message(m)
                && m["type"] == "message"
                && (m["subtype"].is_null() || app.is_some() && m["subtype"] == "bot_message")
                && m["edited"].is_null()
                && (app.is_some() || m["app_id"].is_null())
                && m["user"] != self.config.bot_user_id
                && m["app_id"] != self.config.app_id
                && !text.is_empty()
                && timestamp(ts)
                && text.to_lowercase().contains(&query)
            {
                messages.push(
                    json!({kind:author,"ts":ts,"text":text.chars().take(400).collect::<String>()}),
                );
                if messages.len() == 10 {
                    break;
                }
            }
        }
        Ok(json!(messages))
    }
    async fn upload_private(
        &self,
        name: &str,
        title: &str,
        data: Vec<u8>,
    ) -> Result<String, FileError> {
        self.put_file(name, title, data, None).await
    }
    async fn direct_prompt(&self, user: &str, blocks: &Value) -> Option<(String, String)> {
        if !valid_id(user, "UW") {
            return None;
        }
        let open = self
            .api_post("conversations.open")
            .json(&json!({"users":user}));
        let data = read(open).await.ok()?;
        let channel = data["channel"]["id"]
            .as_str()
            .filter(|c| valid_id(c, "D"))?;
        let send = self.api_post("chat.postMessage").json(&json!({
            "channel":channel,"text":"Hoot has a question for you","blocks":blocks,
            "unfurl_links":false,"unfurl_media":false
        }));
        let (status, response) = request(send).await.ok()?;
        match delivery(status, &response, channel) {
            Delivery::Sent(ts) => Some((channel.to_owned(), ts)),
            _ => None,
        }
    }
    async fn send_private(&self, user: &str, name: &str, data: Vec<u8>) -> Result<(), FileError> {
        if !valid_id(user, "UW") {
            return Err(FileError::Failed);
        }
        let opened = self
            .files_call(
                self.api_post("conversations.open")
                    .json(&json!({"users":user})),
            )
            .await?;
        let channel = opened["channel"]["id"].as_str().unwrap_or_default();
        if !valid_id(channel, "D") {
            return Err(FileError::Failed);
        }
        self.put_file(name, name, data, Some((channel, None)))
            .await?;
        Ok(())
    }
    async fn stage_file(&self, name: &str, data: Vec<u8>) -> Result<String, FileError> {
        self.upload_bytes(name, data).await
    }
    async fn share_file(
        &self,
        target: FileTarget<'_>,
        name: &str,
        id: &str,
    ) -> Result<(), FileError> {
        if target.team_id != self.config.team_id
            || target.generation != self.config.generation
            || !valid_id(target.channel, "C")
            || !timestamp(target.root)
            || !valid_id(id, "F")
        {
            return Err(FileError::Failed);
        }
        self.complete_upload(id, name, Some((target.channel, Some(target.root))))
            .await
    }
    async fn post_visual(&self, job: &Job, visual: &VisualPost) -> Delivery {
        if job.team_id != self.config.team_id || job.generation != self.config.generation {
            return Delivery::Rejected;
        }
        let Some(body) = visual_message(job.id, &job.actor, &job.channel, &job.root, visual) else {
            return Delivery::Rejected;
        };
        match request(self.api_post("chat.postMessage").json(&body)).await {
            // Slack may still be processing a fresh upload. Retry later.
            Ok((status, data)) if data["error"] == "invalid_blocks" && status.is_success() => {
                Delivery::Retry
            }
            Ok((status, data)) => delivery(status, &data, &job.channel),
            Err(_) => Delivery::Uncertain,
        }
    }
    async fn login_prompt(&self, job: &Job, text: &str, ticket: uuid::Uuid) -> Result<()> {
        ensure!(
            valid_id(&job.channel, "C") && valid_id(&job.actor, "UW") && timestamp(&job.root),
            "invalid login target"
        );
        let body = json!({"channel":job.channel,"user":job.actor,"thread_ts":job.root,
            "text":"Additional authorization requested by Hoot","unfurl_links":false,"unfurl_media":false,
            "blocks":[{"type":"section","text":{"type":"mrkdwn","text":text,"verbatim":true}},
            {"type":"actions","block_id":format!("mcp:{ticket}"),"elements":[
                {"type":"button","text":{"type":"plain_text","text":"I’ve signed in"},"action_id":"hoot_mcp_resume","value":ticket},
                {"type":"button","text":{"type":"plain_text","text":"Cancel"},"action_id":"hoot_mcp_cancel","value":ticket}]}]});
        read(self.api_post("chat.postEphemeral").json(&body)).await?;
        Ok(())
    }
    async fn choice_prompt(&self, job: &Job, blocks: &Value) -> Delivery {
        if !valid_id(&job.channel, "C") || !timestamp(&job.root) || !blocks.is_array() {
            return Delivery::Rejected;
        }
        let send = self.api_post("chat.postEphemeral").json(&json!({
            "channel":job.channel,"user":job.actor,"thread_ts":job.root,
            "text":"Hoot needs your choice to continue.","unfurl_links":false,
            "unfurl_media":false,"blocks":blocks
        }));
        match request(send).await {
            Ok((status, body)) => private_delivery(status, &body, &job.channel),
            Err(_) => Delivery::Uncertain,
        }
    }
    async fn ephemeral(
        &self,
        channel: &str,
        user: &str,
        thread: Option<&str>,
        text: &str,
    ) -> Result<()> {
        ensure!(
            valid_id(channel, "C") && valid_id(user, "UW") && thread.is_none_or(timestamp),
            "invalid ephemeral target"
        );
        let mut body = json!({"channel":channel,"user":user,"text":text,"unfurl_links":false,"unfurl_media":false});
        if let Some(thread) = thread {
            body["thread_ts"] = json!(thread);
        }
        read(self.api_post("chat.postEphemeral").json(&body)).await?;
        Ok(())
    }
    async fn verify(&self) -> Result<()> {
        let data = lookup(
            self.http
                .post(format!("{}/auth.test", self.api()))
                .bearer_auth(&self.config.bot_token),
        )
        .await?;
        let id = data["bot_id"].as_str().unwrap_or_default();
        ensure!(
            data["team_id"] == self.config.team_id
                && data["user_id"] == self.config.bot_user_id
                && valid_id(id, "B"),
            "Slack bot identity mismatch"
        );
        // auth.test identifies the workspace and bot user. bots.info binds
        // that bot to the configured app, which also owns the event stream.
        let info = lookup(self.get("bots.info").query(&[("bot", id)])).await?;
        ensure!(
            installed_bot(
                &info["bot"],
                id,
                &self.config.bot_user_id,
                &self.config.app_id
            ),
            "Slack bot installation mismatch"
        );
        Ok(())
    }

    async fn verify_socket(&self) -> Result<()> {
        let crate::config::SlackTransport::Socket(token) = &self.config.transport else {
            return Ok(());
        };
        let stream = ingress::open(&self.http, token).await?;
        ingress::probe(stream, &self.config.app_id).await
    }

    async fn member(&self, id: &str) -> Result<Member> {
        ensure!(valid_id(id, "UW"), "Invalid Slack user");
        let team = &self.config.team_id;
        let member = lookup(self.get("users.info").query(&[("user", id)]))
            .await
            .and_then(|data| parse_member(&data["user"], team, id));
        // A live answer refreshes what read-only requests may reuse, and an
        // ineligible member or a failed lookup removes it at once.
        self.members.observe(team, id, &member);
        member
    }

    async fn recent_member(&self, id: &str) -> Result<Member> {
        ensure!(valid_id(id, "UW"), "Invalid Slack user");
        match self.members.recent(&self.config.team_id, id) {
            Some(member) => Ok(member),
            None => self.member(id).await,
        }
    }

    async fn channel(&self, id: &str, actor: Option<&str>) -> Result<Channel> {
        ensure!(valid_id(id, "C"), "Invalid Slack channel");
        let data = lookup(self.get("conversations.info").query(&[("channel", id)])).await?;
        let channel = parse_channel(&data["channel"], &self.config.team_id)
            .filter(|c| c.id == id)
            .ok_or_else(|| anyhow!("Ineligible Slack channel"))?;
        // conversations.info can omit is_member. Require positive proof
        // for both identities across the paginated channel roster.
        let mut required = vec![self.config.bot_user_id.as_str()];
        if let Some(actor) = actor {
            ensure!(valid_id(actor, "UW"), "Invalid Slack user");
            required.push(actor);
        }
        self.pages("conversations.members", &[("channel", id)], |page| {
            let users = page["members"]
                .as_array()
                .ok_or_else(|| anyhow!("Invalid member list"))?;
            required.retain(|id| !users.iter().any(|v| v == *id));
            Ok(required.is_empty())
        })
        .await?;
        ensure!(required.is_empty(), "Slack channel membership required");
        Ok(channel)
    }

    async fn channels(&self) -> Result<Vec<Channel>> {
        let mut result = Vec::new();
        self.pages(
            "conversations.list",
            &[("types", "public_channel"), ("exclude_archived", "true")],
            |page| {
                let channels = page["channels"]
                    .as_array()
                    .ok_or_else(|| anyhow!("Invalid channel list"))?;
                result.extend(
                    channels
                        .iter()
                        .filter(|c| c["is_member"] == true)
                        .filter_map(|c| parse_channel(c, &self.config.team_id)),
                );
                Ok(false)
            },
        )
        .await?;
        result.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(result)
    }

    async fn acknowledge(&self, job: &Job) -> Result<bool> {
        ensure!(
            job.team_id == self.config.team_id
                && job.generation == self.config.generation
                && job.watch_parent.is_none(),
            "invalid reaction target"
        );
        self.add_owl(&job.channel, &job.ts).await
    }

    fn working_scope_missing(&self) -> bool {
        self.working_scope_missing.load(Ordering::Relaxed)
    }

    async fn react(&self, job: &Job, ts: &str, emoji: &str) -> Result<(), &'static str> {
        const FAILED: &str = "Slack did not add it. Go on without it.";
        if job.team_id != self.config.team_id
            || job.generation != self.config.generation
            || !valid_id(&job.channel, "C")
            || !timestamp(ts)
        {
            return Err(FAILED);
        }
        let (status, data) = request(self.api_post("reactions.add").json(&json!({
            "channel":job.channel,"timestamp":ts,"name":emoji,
        })))
        .await
        .map_err(|_| FAILED)?;
        match data["error"].as_str() {
            _ if status.is_success() && data["ok"] == true => Ok(()),
            Some("already_reacted") => Ok(()),
            Some("invalid_name") => Err("This workspace has no emoji with that name."),
            _ => Err(FAILED),
        }
    }

    async fn withdraw_acknowledgement(&self, job: &Job) -> Result<()> {
        ensure!(
            job.team_id == self.config.team_id
                && job.generation == self.config.generation
                && !job.scheduled
                && job.watch_parent.is_none()
                && !job.ts.starts_with("button:"),
            "invalid reaction target"
        );
        let (status, data) = request(self.api_post("reactions.remove").json(&json!({
            "channel": job.channel,
            "timestamp": job.ts,
            "name": "owl",
        })))
        .await?;
        ensure!(
            status.is_success() && (data["ok"] == true || data["error"] == "no_reaction"),
            "Slack reaction unavailable"
        );
        Ok(())
    }

    async fn working(&self, job: &Job, status: &str) -> Result<()> {
        let state = if status.is_empty() {
            "active"
        } else {
            "processing"
        };
        self.session_status(job, state, status).await
    }

    async fn agent_status(&self, job: &Job, status: &str) -> Result<()> {
        let fallback = match status {
            "active" => "",
            "suspended" => "is waiting…",
            _ => "is working…",
        };
        self.session_status(job, status, fallback).await
    }

    async fn plan_post(&self, body: &Value) -> Delivery {
        let Some(channel) = body["channel"].as_str().filter(|id| valid_id(id, "C")) else {
            return Delivery::Rejected;
        };
        if !body["thread_ts"].as_str().is_some_and(timestamp) {
            return Delivery::Rejected;
        }
        let plan = body["blocks"][0]["type"] == "plan";
        for plain in [plan && self.plain_plan_blocks.load(Ordering::Relaxed), true] {
            let fallback = plain.then(|| plain_plan(body));
            let req = self
                .api_post("chat.postMessage")
                .json(fallback.as_ref().unwrap_or(body));
            match request(req).await {
                Ok((_, data))
                    if plan
                        && !plain
                        && data["ok"] == false
                        && data["error"] == "invalid_blocks" =>
                {
                    self.plain_plan_blocks.store(true, Ordering::Relaxed);
                }
                Ok((status, data)) => return delivery(status, &data, channel),
                Err(_) => return Delivery::Uncertain,
            }
        }
        Delivery::Rejected
    }

    async fn plan_update(&self, body: &Value) -> EditDelivery {
        if self.plain_plan_blocks.load(Ordering::Relaxed) {
            return self.update(&plain_plan(body)).await;
        }
        let result = self.update(body).await;
        if matches!(result, EditDelivery::Rejected("invalid_blocks")) {
            self.plain_plan_blocks.store(true, Ordering::Relaxed);
            return self.update(&plain_plan(body)).await;
        }
        result
    }

    async fn replace_login(&self, hook: &str, status: &str) -> bool {
        response_hook(hook) && self.replace_ephemeral(hook, &json!({"text":status,"blocks":[{"type":"section","text":{"type":"plain_text","text":status}}]})).await.is_ok_and(|r|r.status().is_success())
    }

    async fn update_private(
        &self,
        body: &Value,
        hook: Option<&str>,
        progress: bool,
    ) -> EditDelivery {
        use EditDelivery::*;
        let Some(ts) = body["ts"].as_str().filter(|s| timestamp(s)) else {
            return Rejected("target_invalid");
        };
        // Ephemeral cards cannot be edited with chat.update. A Slack action
        // URL is a short-lived credential, so send only the replacement and
        // never attach our bot token.
        if let Some(url) = hook.filter(|s| response_hook(s)) {
            let result = self.replace_ephemeral(url, body).await;
            match result {
                Ok(r) if r.status().is_success() => return Applied(ts.into()),
                Ok(r) if r.status() == StatusCode::TOO_MANY_REQUESTS => return RetryAfter(5),
                Err(_) => return Uncertain,
                _ => (),
            }
        }
        // Expiry and typed decisions have no response URL. Never fall back
        // to a public post, even if Slack cannot deliver privately.
        if progress {
            return Applied(ts.into());
        }
        let mut notice = body.clone();
        notice.as_object_mut().unwrap().remove("ts");
        match request(self.api_post("chat.postEphemeral").json(&notice)).await {
            Ok((status, data)) if status.is_success() && data["ok"] == true => {
                if body["blocks"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|b| b["type"] == "actions"))
                {
                    return match data["message_ts"].as_str().filter(|s| timestamp(s)) {
                        Some(new_ts) => Applied(new_ts.into()),
                        None => Uncertain,
                    };
                }
                Applied(ts.into())
            }
            Ok((status, _)) if status == StatusCode::TOO_MANY_REQUESTS => RetryAfter(5),
            _ => Rejected("private_delivery_failed"),
        }
    }

    async fn update(&self, body: &Value) -> EditDelivery {
        use EditDelivery::*;
        let Ok(response) = self
            .api_post("chat.update")
            .json(body)
            .timeout(Duration::from_secs(8))
            .send()
            .await
        else {
            return Uncertain;
        };
        let delay = crate::providers::retry::after(&response)
            .as_secs()
            .clamp(1, 86400) as u32;
        let Ok((status, data)) = response_data(response).await else {
            return Uncertain;
        };
        if status == StatusCode::TOO_MANY_REQUESTS {
            return RetryAfter(delay);
        }
        if data["ok"] == false && data["error"] == "invalid_blocks" {
            return Rejected("invalid_blocks");
        }
        if status.is_client_error() {
            return Rejected("slack_rejected");
        }
        if data["ok"] == false {
            return match data["error"].as_str() {
                Some("ratelimited" | "rate_limited") => RetryAfter(delay),
                Some("message_not_found" | "cant_update_message") => Rejected("target_missing"),
                Some("invalid_auth" | "token_revoked" | "account_inactive" | "token_expired") => {
                    Rejected("installation_invalid")
                }
                Some(
                    "channel_not_found" | "is_archived" | "not_in_channel" | "no_permission"
                    | "missing_scope",
                ) => Rejected("channel_inaccessible"),
                Some(
                    "internal_error" | "fatal_error" | "service_unavailable" | "request_timeout",
                ) => Uncertain,
                _ => Rejected("slack_rejected"),
            };
        }
        match delivery(status, &data, body["channel"].as_str().unwrap_or_default()) {
            Delivery::Sent(ts) if body["ts"] == ts => Applied(ts),
            _ => Uncertain,
        }
    }

    async fn post(&self, job: &Job, text: &str) -> Delivery {
        let chars = text.chars().count();
        if job.team_id != self.config.team_id || job.generation != self.config.generation {
            tracing::warn!(
                event = "slack.reply",
                outcome = "rejected",
                reason = "stale_installation",
                chars,
                "reply not attempted"
            );
            return Delivery::Rejected;
        }
        let message = if let Some(parts) = &job.slack_parts {
            parts.first().and_then(|part| part_message(job, part))
        } else {
            reply(
                job.id,
                &job.actor,
                &job.channel,
                &job.root,
                text,
                job.pinned_grants(),
                &self.config.public_url,
            )
        };
        let Some(mut body) = message else {
            let reason = unpostable(&job.actor, &job.channel, &job.root, text);
            tracing::warn!(
                event = "slack.reply",
                outcome = "rejected",
                reason,
                chars,
                "reply not attempted"
            );
            return Delivery::Rejected;
        };
        if let Some(proposal) = &job.proposal {
            body["user"] = json!(job.actor);
            body.as_object_mut().unwrap().remove("reply_broadcast");
            body["text"] = json!(markdown::escaped(text));
            body["parse"] = json!("none");
            add_controls(&mut body, job.id, proposal);
        }
        let ephemeral = job.proposal.is_some();
        let req = self
            .api_post(if ephemeral {
                "chat.postEphemeral"
            } else {
                "chat.postMessage"
            })
            .json(&body);
        let started = std::time::Instant::now();
        let result = request(req).await;
        let elapsed_ms = crate::telemetry::ms(started.elapsed());
        match result {
            Ok((status, data)) => {
                let truncated = data["response_metadata"]["warnings"]
                    .as_array()
                    .is_some_and(|warnings| warnings.iter().any(|w| w == "message_truncated"));
                let delivery = if truncated
                    && job
                        .proposal
                        .as_ref()
                        .is_some_and(|p| p["action"].get("ProposePr").is_some())
                {
                    // A partial review must never become an approvable receipt.
                    Delivery::Rejected
                } else if ephemeral {
                    private_delivery(status, &data, &job.channel)
                } else {
                    delivery(status, &data, &job.channel)
                };
                let (outcome, reason) = match &delivery {
                    Delivery::Sent(_) if truncated => ("sent", "truncated"),
                    Delivery::Sent(_) => ("sent", "ok"),
                    Delivery::Retry => ("retry", "rate_limited"),
                    Delivery::Rejected => ("rejected", "slack_error"),
                    Delivery::Uncertain if !status.is_success() => ("uncertain", "http_status"),
                    Delivery::Uncertain => ("uncertain", "unexpected_response"),
                };
                let code = crate::telemetry::slack_code(&data);
                let status = status.as_u16();
                if matches!(delivery, Delivery::Sent(_)) && !truncated {
                    tracing::info!(
                        event = "slack.reply",
                        outcome,
                        reason,
                        status,
                        chars,
                        elapsed_ms,
                        "Slack reply posted"
                    );
                } else {
                    tracing::warn!(
                        event = "slack.reply",
                        outcome,
                        reason,
                        code,
                        status,
                        truncated,
                        chars,
                        elapsed_ms,
                        "Slack reply not cleanly posted"
                    );
                }
                delivery
            }
            Err(e) => {
                let c = crate::telemetry::cause(&e);
                tracing::warn!(
                    event = "slack.reply",
                    outcome = "uncertain",
                    reason = "slack_unreachable",
                    cause = c.detail,
                    chars,
                    elapsed_ms,
                    "Slack reply outcome unknown, the run will reconcile"
                );
                Delivery::Uncertain
            }
        }
    }

    async fn reconcile(&self, _job: &Job) -> Result<Option<String>> {
        // Slack bot tokens cannot read public-channel threads via
        // conversations.replies. Socket Mode confirms our bot's own message
        // echo transactionally. A missing echo never authorizes a second send.
        Ok(None)
    }
}
