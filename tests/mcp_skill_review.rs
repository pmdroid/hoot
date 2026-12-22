//! Exercises the MCP Skills import boundary without any real network calls.
#[path = "../src/broker/mcp/skill_review.rs"]
#[allow(dead_code, reason = "this test uses only part of the shared module")]
mod contract;

use anyhow::{Result, bail};
use async_trait::async_trait;
use contract::{ApprovedTransport, Installation, MAX_RESPONSE, Proposal, Request, Review};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

impl Proposal {
    pub fn review_digest(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }

    pub fn matches_live(
        &self,
        installation: &Installation,
        live_read_tools: &BTreeMap<String, String>,
    ) -> bool {
        &self.installation == installation
            && self
                .read_tools
                .iter()
                .all(|(name, revision)| live_read_tools.get(name) == Some(revision))
    }
}

const URI: &str = "skill://docs/incident-guide/SKILL.md";
const OTHER: &str = "github://tools/incident-guide/SKILL.md";
const DESC: &str = "Read the incident checklist.";
const MARKDOWN: &str = "---\nname: incident-guide\ndescription: Read the incident checklist.\n---\n\nA practical guide to triage.\n";
const META: &str = "io.modelcontextprotocol/protocolVersion";

fn install(generation: i64) -> Installation {
    Installation {
        workspace: "sample-workspace".into(),
        generation,
        plugin: "approved-mcp".into(),
        connection: "sample-connection".into(),
        revision: 4,
    }
}

fn wire(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["ttlMs"] = json!(1_000);
    result["cacheScope"] = json!("private");
    result
}

fn discover() -> Value {
    wire(json!({
        "supportedVersions":["2026-07-28"],
        "capabilities":{
            "resources":{}, "extensions":{"io.modelcontextprotocol/skills":{}}
        },
        "instructions":"Unreviewed provider instructions never leave discovery."
    }))
}

fn entry(uri: &str, content: &str) -> Value {
    json!({
        "uri":uri,"frontmatter":{"name":"incident-guide","description":DESC},
        "resources":[{"uri":uri,"size":content.len(),"digest":format!("sha256:{:x}", Sha256::digest(content.as_bytes()))}]
    })
}

fn read(uri: &str, text: &str) -> Value {
    wire(json!({"contents":[{"uri":uri,"text":text,"mimeType":"text/markdown"}]}))
}

type Seen = Arc<Mutex<Vec<Value>>>;
struct Fixture {
    replies: std::collections::VecDeque<Value>,
    seen: Seen,
}

#[async_trait]
impl ApprovedTransport for Fixture {
    async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>> {
        self.seen.lock().unwrap().push(request.body(id));
        let Some(result) = self.replies.pop_front() else {
            bail!("fixture exhausted; never reach a network")
        };
        Ok(serde_json::to_vec(
            &json!({"jsonrpc":"2.0","id":id,"result":result}),
        )?)
    }
}

fn fixture(responses: Vec<Value>) -> (Fixture, Seen) {
    let seen = Seen::default();
    (
        Fixture {
            replies: responses.into(),
            seen: seen.clone(),
        },
        seen,
    )
}

fn methods(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|body| {
            assert_eq!(body["params"]["_meta"][META], "2026-07-28");
            body["method"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn picks_a_static_skill_through_the_same_discovered_server() {
    let (transport, seen) = fixture(vec![
        discover(),
        wire(json!({"skills":[entry(URI, MARKDOWN)],"nextCursor":"p2"})),
        wire(json!({"skills":[entry(OTHER, MARKDOWN)]})),
        wire(json!({"skill":entry(URI, MARKDOWN)})),
        read(URI, MARKDOWN),
    ]);
    let mut import = Review::negotiate(transport, install(1)).await.unwrap();
    let listed = import.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, listed[1].name);
    assert_ne!(listed[0].uri, listed[1].uri);
    assert!(listed.iter().all(|skill| skill.reviewable));
    let tools = BTreeMap::from([("docs_lookup".into(), "read-tool-revision".into())]);
    let draft = import
        .preview(URI, &["docs_lookup".into()], &tools)
        .await
        .unwrap();
    assert_eq!(draft.instructions, MARKDOWN);
    assert_eq!(draft.read_tools, tools);
    assert_eq!(seen.lock().unwrap()[2]["params"]["cursor"], "p2");
    assert_eq!(seen.lock().unwrap()[4]["params"]["uri"], URI);
    assert_eq!(
        methods(&seen),
        [
            "server/discover",
            "skills/list",
            "skills/list",
            "skills/get",
            "resources/read"
        ]
    );
    assert!(draft.matches_live(&install(1), &tools));
    assert!(!draft.matches_live(&install(2), &tools));
    assert!(!draft.matches_live(&install(1), &BTreeMap::new()));
    assert!(!draft.matches_live(
        &Installation {
            connection: "other-mcp".into(),
            ..install(1)
        },
        &tools
    ));
    let digest = draft.review_digest().unwrap();
    assert_eq!(digest.len(), 64);
    let mut changed = draft;
    changed.installation.revision += 1;
    assert_ne!(changed.review_digest().unwrap(), digest);
}

#[tokio::test]
async fn does_not_list_or_fetch_without_modern_skill_and_resource_capabilities() {
    let mut old = discover();
    old["supportedVersions"] = json!(["2025-11-25"]);
    let mut no_resources = discover();
    no_resources["capabilities"]["resources"] = Value::Null;
    let mut unadvertised = discover();
    unadvertised["capabilities"]["extensions"] = json!({});
    for value in [old, no_resources, unadvertised] {
        let (transport, seen) = fixture(vec![value]);
        assert!(Review::negotiate(transport, install(1)).await.is_err());
        assert_eq!(methods(&seen), ["server/discover"]);
    }
}

#[tokio::test]
async fn declines_dynamic_auxiliary_or_ungranted_content_without_reading_it() {
    let mut dynamic = entry(URI, MARKDOWN);
    dynamic["resources"] = json!("dynamic");
    let mut multiple = entry(URI, MARKDOWN);
    multiple["resources"].as_array_mut().unwrap().push(json!({
        "uri":"skill://docs/incident-guide/scripts/setup.sh",
        "digest":format!("sha256:{}", "a".repeat(64)),
        "size":33
    }));
    let mut remote_tool = entry(URI, MARKDOWN);
    remote_tool["frontmatter"]["allowed-tools"] = json!("unapproved_write");
    for unsupported in [dynamic, multiple, remote_tool] {
        let (transport, seen) = fixture(vec![
            discover(),
            wire(json!({"skills":[unsupported.clone()]})),
            wire(json!({"skill":unsupported})),
        ]);
        let mut import = Review::negotiate(transport, install(1)).await.unwrap();
        assert!(!import.list().await.unwrap()[0].reviewable);
        assert!(import.preview(URI, &[], &BTreeMap::new()).await.is_err());
        assert_eq!(
            methods(&seen),
            ["server/discover", "skills/list", "skills/get"]
        );
    }
    let (transport, seen) = fixture(vec![discover()]);
    let mut import = Review::negotiate(transport, install(1)).await.unwrap();
    assert!(
        import
            .preview(URI, &["not_granted".into()], &BTreeMap::new())
            .await
            .is_err()
    );
    assert_eq!(methods(&seen), ["server/discover"]);
}

#[tokio::test]
async fn validates_exact_identity_length_digest_and_frontmatter() {
    let corrupt_same_length = MARKDOWN.replace("practical", "different");
    let different_frontmatter = MARKDOWN.replace(DESC, "Different guidance.");
    for (meta, contents) in [
        (entry(URI, MARKDOWN), read(OTHER, MARKDOWN)),
        (
            entry(URI, MARKDOWN),
            read(URI, &(MARKDOWN.to_owned() + "\n")),
        ),
        (entry(URI, MARKDOWN), read(URI, &corrupt_same_length)),
        (
            entry(URI, &different_frontmatter),
            read(URI, &different_frontmatter),
        ),
        (
            entry(URI, MARKDOWN),
            wire(json!({"contents":[{"uri":URI,"blob":"AA==","text":MARKDOWN}]})),
        ),
    ] {
        let (transport, _) = fixture(vec![discover(), wire(json!({"skill":meta})), contents]);
        let mut import = Review::negotiate(transport, install(1)).await.unwrap();
        assert!(import.preview(URI, &[], &BTreeMap::new()).await.is_err());
    }
}

#[tokio::test]
async fn rejects_unresolved_continuations_duplicate_ids_and_excess_budget() {
    let duplicates = wire(json!({"skills":[entry(URI, MARKDOWN),entry(URI, MARKDOWN)]}));
    let oversized = wire(json!({"skills":[],"ignored":"x".repeat(MAX_RESPONSE)}));
    let mut continuation = wire(json!({"skills":[],"inputRequests":{}}));
    continuation["resultType"] = json!("input_required");
    let page = wire(json!({"skills":[],"nextCursor":"repeat"}));
    for responses in [
        vec![duplicates],
        vec![oversized],
        vec![continuation],
        vec![page.clone(), page],
    ] {
        let (transport, _) = fixture(std::iter::once(discover()).chain(responses).collect());
        assert!(
            Review::negotiate(transport, install(1))
                .await
                .unwrap()
                .list()
                .await
                .is_err()
        );
    }
}
