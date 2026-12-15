use super::*;
use crate::policy::{AccessPolicy, Audience, Request, TeamPolicy};

const KEY: &str = "fixture-agent-key-0001";

fn start(prompt: &str) -> Start {
    Start {
        provider: fixture().id.clone(),
        prompt: prompt.into(),
    }
}

#[test]
fn targets_prompts_and_task_ids_are_checked_by_the_host() {
    for ok in ["acme/shop", "a-b/c.d_e", "x/y"] {
        assert!(repository(ok), "{ok}");
    }
    for bad in [
        "acme",
        "acme/",
        "/shop",
        "acme/shop/x",
        "acme/..",
        "-a/b",
        "a/b c",
    ] {
        assert!(!repository(bad), "{bad}");
    }
    assert!(start("Fix the test.\nThen explain.").valid());
    for bad in ["", "   ", "bell\u{7}", &"x".repeat(MAX_PROMPT + 1)] {
        assert!(!start(bad).valid());
    }
    // Code points, not bytes, so multibyte prompts match the Zod schema.
    assert!(start(&"é".repeat(MAX_PROMPT)).valid());
    assert!(
        !Start {
            provider: "other".into(),
            prompt: "x".into()
        }
        .valid()
    );
    for (id, ok) in [
        ("task_1-A", true),
        ("", false),
        ("../x", false),
        ("a b", false),
    ] {
        assert_eq!(task_id(id), ok, "{id}");
    }
    assert!(
        !Status {
            provider: fixture().id.clone(),
            task_id: Some("a/b".into())
        }
        .valid()
    );
}

#[test]
fn confirmation_shows_provider_destination_target_prompt_and_cost() {
    let prompt = "Fix the failing checkout test.";
    let target = json!({
        "provider": fixture().id, "target": "acme/shop", "prompt": prompt,
        "body": {"instructions": prompt, "repository": "acme/shop", "auto_pr": false},
        "credential_revision": 4,
    });
    let text = describe(&start(prompt), &target).unwrap();
    for part in [
        "Start a billable Agent fixture cloud agent task",
        "Provider: Agent fixture",
        "Destination: POST https://agents.example/v1/tasks",
        "Target: acme/shop",
        &format!("Prompt:\n{prompt}\n"),
        r#""instructions":"(prompt above)""#,
        r#""repository":"(target above)""#,
        r#""auto_pr":false"#,
        "Side effects: The agent may push a branch",
        "bills this run",
        "never retries the launch",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(!text.contains(KEY));
    // A stored target can never show a different prompt than the action.
    assert!(describe(&start("Something else"), &target).is_err());
}

#[test]
fn results_are_bounded_sanitized_and_links_stay_on_the_provider() {
    let cleaned = clean(&format!("ok\u{7}\u{1b}[31m {KEY}\nnext"), KEY, 1500);
    assert_eq!(cleaned, "ok  [31m [redacted]\nnext");
    assert_eq!(clean(&"x".repeat(5000), KEY, 1500).chars().count(), 1500);
    assert_eq!(
        link(fixture(), Some("https://agents.example/tasks/t1")),
        "https://agents.example/tasks/t1"
    );
    for bad in [
        "https://evil.example/tasks/t1",
        "http://agents.example/tasks/t1",
        "https://agents.example/tasks/t1 <!channel>",
        "https://agents.example/tasks/t1|click",
        &format!("https://agents.example/tasks/{}", "x".repeat(600)),
    ] {
        assert_eq!(link(fixture(), Some(bad)), "", "{bad}");
    }
    assert_eq!(link(fixture(), None), "");
}

#[tokio::test]
async fn fixture_planner_shapes_the_body_and_projects_results_in_quickjs() -> Result<()> {
    let prompt = "Fix the failing checkout test.";
    let request = "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10";
    let args = json!({"prompt":prompt,"target":"acme/shop","request_id":request});
    let body = step(
        fixture(),
        json!({"operation":"start","args":args,"results":[]}),
        "launch",
    )
    .await?;
    assert_eq!(
        body,
        json!({"client_task_id":request,"instructions":prompt,"repository":"acme/shop","auto_pr":false})
    );
    assert!(body_ok(&body, prompt, "acme/shop"));
    assert!(!body_ok(&body, "Another prompt", "acme/shop"));
    assert!(!body_ok(&body, prompt, "acme/other"));
    assert!(!body_ok(
        &json!({"p":prompt,"t":"acme/shop","pad":"x".repeat(MAX_BODY)}),
        prompt,
        "acme/shop"
    ));

    let response = json!({"id":request,"run":{"id":"r1","state":"RUNNING"},
        "web_url":"https://agents.example/tasks/t1"});
    let launched = step(
        fixture(),
        json!({"operation":"start","args":args,"results":[response]}),
        "done",
    )
    .await?;
    let ids: RemoteIds = serde_json::from_value(launched["ids"].clone())?;
    assert_eq!(
        fixture().status_paths(&ids).unwrap(),
        [
            format!("/v1/tasks/{request}/runs/r1"),
            format!("/v1/tasks/{request}/runs/r1/items")
        ]
    );
    assert_eq!(fixture().primary(&ids), Some(request));
    assert_eq!(status_of(&launched), Some("running"));

    let run = json!({"state":"DONE"});
    let items = json!({"data":[{"type":"reasoning","text":"hidden"},
        {"type":"message","role":"assistant","text":"Opened a fix."},
        {"type":"tool_output","text":"raw"}]});
    let projected = step(
        fixture(),
        json!({"operation":"status","args":{"ids":ids},"results":[run,items]}),
        "done",
    )
    .await?;
    assert_eq!(status_of(&projected), Some("completed"));
    assert_eq!(projected["summary"], "Opened a fix.");
    let waiting = step(
        fixture(),
        json!({"operation":"status","args":{"ids":ids},"results":[{"state":"NEEDS_INPUT"},{"data":[]}]}),
        "done",
    )
    .await?;
    assert_eq!(status_of(&waiting), Some("waiting"));
    // Unknown states and malformed steps never become a status.
    let bad = json!({"operation":"status","args":{"ids":ids},"results":[{"state":"??"},{}]});
    assert!(step(fixture(), bad, "done").await.is_err());
    let wrong_kind = json!({"operation":"start","args":args,"results":[]});
    assert!(step(fixture(), wrong_kind, "done").await.is_err());
    Ok(())
}

fn grant(plugin: &str, operation: Access, revision: i64) -> crate::Grant {
    crate::Grant {
        plugin: plugin.into(),
        connection: SHARED.into(),
        operation,
        resource: json!({"target":"acme/shop"}),
        capabilities: vec![CAPABILITY.into()],
        revision,
        approved: true,
    }
}

fn workspace(grants: Vec<crate::Grant>) -> Workspace {
    Workspace {
        team_id: "T1".into(),
        generation: 1,
        active: true,
        channel: "C1".into(),
        scope_revision: 1,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: String::new(),
        project: String::new(),
        project_id: String::new(),
        environment: String::new(),
        revision: 1,
        linear_scope: String::new(),
        linear_oauth: false,
        linear_writes: false,
        reply_mode: "mentions".into(),
        github_owner: String::new(),
        datadog_site: String::new(),
        pending_sources: vec![],
        grants: sqlx::types::Json(grants),
    }
}

#[test]
fn policy_allows_agent_runs_only_through_the_pinned_channel_grant() {
    let bound = || {
        vec![
            grant("agent_fixture", Access::Read, 3),
            grant("agent_fixture", Access::Write, 3),
        ]
    };
    let pinned = bound();
    let request = |channel, plugin, operation| Request {
        team_id: "T1",
        generation: 1,
        channel,
        actor: "U1",
        root: "100.1",
        run_id: None,
        operation,
        plugin,
        pinned: Some(pinned.as_slice()),
        audience: Audience::SharedChannel,
        scope_revision: 1,
    };
    use crate::policy::Operation::{PluginRead, PluginWrite};
    let decide = |w: &Workspace, r: &Request<'_>| TeamPolicy.decide(w, r).allowed;
    let live = workspace(bound());
    assert!(decide(&live, &request("C1", "agent_fixture", PluginWrite)));
    assert!(decide(&live, &request("C1", "agent_fixture", PluginRead)));
    assert!(!decide(&live, &request("C1", "other_agent", PluginWrite)));
    assert!(!decide(&live, &request("C2", "agent_fixture", PluginWrite)));
    // Removal, rotation (a new revision) and a pause all deny a pinned run.
    assert!(!decide(
        &workspace(vec![]),
        &request("C1", "agent_fixture", PluginWrite)
    ));
    let rotated = workspace(vec![
        grant("agent_fixture", Access::Read, 4),
        grant("agent_fixture", Access::Write, 4),
    ]);
    assert!(!decide(
        &rotated,
        &request("C1", "agent_fixture", PluginWrite)
    ));
    let mut paused = live.clone();
    paused.active = false;
    assert!(!decide(
        &paused,
        &request("C1", "agent_fixture", PluginWrite)
    ));
}

#[test]
fn the_fixture_setup_binds_the_contract_fields() {
    let setup = fixture_setup();
    let entry = setup
        .registry
        .entry("agent_fixture")
        .expect("fixture entry");
    assert!(fixture().matches(entry));
    assert_eq!(fixture().auth, "agent_fixture_key");
    assert_eq!(fixture().fields.channel, "channel");
    assert_eq!(fixture().fields.target, "repository");
    assert_eq!(fixture().fields.expires.as_deref(), Some("expiresOn"));
    // The settings host's sample entry has a different key and target, so the
    // fixture contract never binds to it.
    let samples = crate::settings::setup::Setup::fixtures(std::sync::Arc::new(
        crate::settings::setup::Unavailable,
    ));
    assert!(!fixture().matches(samples.registry.entry("sample_agent").unwrap()));
}

#[test]
fn connections_expire_and_stay_on_their_channel_and_target() {
    let c = |channel: &str, target: &str, expires_on| Connection {
        revision: 1,
        key: Zeroizing::new(KEY.into()),
        channel: channel.into(),
        target: target.into(),
        expires_on,
    };
    let today = chrono::Utc::now().date_naive();
    assert!(c("C1", "acme/shop", None).usable(fixture(), "C1"));
    assert!(c("C1", "acme/shop", Some(today)).usable(fixture(), "C1"));
    assert!(!c("C1", "acme/shop", today.pred_opt()).usable(fixture(), "C1"));
    assert!(!c("C1", "acme/shop", None).usable(fixture(), "C2"));
    assert!(!c("C1", "not a repo", None).usable(fixture(), "C1"));
}

#[test]
fn contracts_come_from_plugins_and_the_host_rechecks_them() {
    let spec = fixture();
    assert_eq!(spec.label, "Agent fixture");
    assert_eq!(spec.api, "https://agents.example");
    assert_eq!(spec.target, Target::Repository);
    assert!(spec.bundle.contains("agent_fixture"));
    // Every plugin under plugins/ is bundled without a Rust registration.
    for id in ["datadog", "github", "linear", "sentry"] {
        assert!(
            crate::plugins::BUNDLES.iter().any(|(b, _)| *b == id),
            "{id}"
        );
    }
    // Production declares no cloud agent until an adapter plugin lands.
    let production = manifest(include_str!(concat!(env!("OUT_DIR"), "/agents.json")));
    assert!(production.agents.is_empty() && production.setup.is_none());

    let good = json!({
        "id": "sample", "name": "Sample", "api": "https://api.sample.dev", "start": "/v1/runs",
        "status": ["/v1/agents/{agent}/runs/{run}", "/v1/agents/{agent}/runs/{run}/items"],
        "headers": {"OpenAI-Beta": "agents=v1"}, "web": "https://sample.dev/runs/",
        "side_effects": "Opens a pull request.", "target_format": "slug",
        "auth": "sample_key", "fields": {"channel": "channel", "target": "project"},
    });
    let build = |edit: &dyn Fn(&mut Value)| {
        let mut raw = good.clone();
        edit(&mut raw);
        serde_json::from_value::<Contract>(raw)
            .map_err(anyhow::Error::from)
            .and_then(|c| {
                Spec::new(
                    c,
                    crate::plugins::Bundle {
                        id: "test",
                        source: "",
                    },
                )
            })
    };
    let spec = build(&|_| {}).unwrap();
    assert_eq!(spec.ids, ["agent", "run"]);
    let ids: RemoteIds = [("agent", "a1"), ("run", "r1")]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
    assert_eq!(
        spec.status_paths(&ids).unwrap(),
        ["/v1/agents/a1/runs/r1", "/v1/agents/a1/runs/r1/items"]
    );
    assert_eq!(spec.primary(&ids), Some("a1"));
    assert!(
        build(&|raw| raw
            .as_object_mut()
            .unwrap()
            .remove("headers")
            .map(drop)
            .unwrap())
        .is_ok()
    );
    let bad: [(&str, Value); 37] = [
        ("api", json!("http://api.sample.dev")),
        ("api", json!("https://api.sample.dev/v1")),
        ("api", json!("https://user@api.sample.dev")),
        ("start", json!("v1/runs")),
        ("start", json!("/v1/../admin")),
        ("start", json!("/v1/runs?x=1")),
        ("start", json!("/v1/runs/")),
        ("status", json!("/v1/runs/")),
        ("status", json!([])),
        ("status", json!(["/v1/runs"])),
        ("status", json!(["/v1/runs/"])),
        ("status", json!(["/v1/runs/{run}x"])),
        ("status", json!(["/v1/runs/{Run}"])),
        ("status", json!(["/v1/runs/{run}/{run}"])),
        ("status", json!(["/v1/../{run}"])),
        ("status", json!(["/v1//{run}"])),
        ("status", json!(["/v1/runs/{run}?x=1"])),
        ("status", json!(["/v1/{a}", "/v1/{a}"])),
        ("status", json!(["/a/{a}", "/b/{a}", "/c/{a}", "/d/{a}"])),
        ("status", json!(["/{a}/{b}/{c}/{d}/{e}"])),
        ("headers", json!({"Authorization": "Bearer x"})),
        ("headers", json!({"X-Api-Key": "x"})),
        ("headers", json!({"Cookie": "a=b"})),
        ("headers", json!({"Host": "evil.example"})),
        ("headers", json!({"Content-Type": "text/plain"})),
        ("headers", json!({"Idempotency-Key": "x"})),
        ("headers", json!({"X-Forwarded-Host": "evil.example"})),
        ("headers", json!({"Bad Name": "x"})),
        ("headers", json!({"X-Version": "a\r\nX-Injected: 1"})),
        ("headers", json!({"X-Version": ""})),
        ("headers", json!({"X-Version": "v1", "x-version": "v2"})),
        (
            "headers",
            json!({"A": "1", "B": "1", "C": "1", "D": "1", "E": "1"}),
        ),
        ("web", json!("https://sample.dev")),
        ("side_effects", json!("")),
        ("target_format", json!("url")),
        ("fields", json!({"channel": "x", "target": "x"})),
        (
            "fields",
            json!({"channel": "c", "target": "t", "expires": "c"}),
        ),
    ];
    for (field, value) in bad {
        assert!(
            build(&|raw| raw[field] = value.clone()).is_err(),
            "{field} {value}"
        );
    }
    assert!(build(&|raw| raw["extra"] = json!(1)).is_err());
    assert!(Target::Slug.check("shop-1.v2"));
    assert!(!Target::Slug.check("a/b"));
    assert!(!Target::Slug.check(".."));
}
