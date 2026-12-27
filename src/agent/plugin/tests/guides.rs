use super::*;

const BUNDLES: &str = include_str!(concat!(env!("OUT_DIR"), "/skill-fixtures.json"));
const ALERT: &str = "signals/investigate_alert";
const MEMO: &str = "memo_fixture/investigate_alert";

fn fixtures() -> (String, Value) {
    // Keep only fixtures that declare guides,
    // keeping the SDK's single-plugin revisions and bodies unchanged.
    let mut tools: Value = serde_json::from_str(FIXTURES).unwrap();
    let mut skills: Value = serde_json::from_str(BUNDLES).unwrap();
    assert_eq!(
        skills["tools_sha256"],
        format!("{:x}", Sha256::digest(FIXTURES))
    );
    tools["providers"].as_array_mut().unwrap().retain(|p| {
        skills["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["plugin"] == p["id"])
    });
    let tools = tools.to_string();
    skills["tools_sha256"] = json!(format!("{:x}", Sha256::digest(&tools)));
    (tools, skills)
}

fn paired() -> Arc<Catalog> {
    let (tools, skills) = fixtures();
    Arc::new(
        Catalog::parse(&tools)
            .unwrap()
            .with_skills(&tools, &skills.to_string())
            .unwrap(),
    )
}

#[test]
fn rejects_stale_metadata_and_corrupt_markdown() {
    let (tools, skills) = fixtures();
    let mut missing = skills.clone();
    missing["plugins"].as_array_mut().unwrap().pop();
    assert!(
        Catalog::parse(&tools)
            .unwrap()
            .with_skills(&tools, &missing.to_string())
            .is_err()
    );
    for path in [
        "/tools_sha256",
        "/plugins/0/tool_revision",
        "/plugins/0/revision",
        "/plugins/0/skills/0/tools/0/name",
        "/plugins/0/bodies/signals~1signals",
    ] {
        let mut bad = skills.clone();
        *bad.pointer_mut(path).unwrap() = json!("untrusted");
        assert!(
            Catalog::parse(&tools)
                .unwrap()
                .with_skills(&tools, &bad.to_string())
                .is_err()
        );
    }
}

#[tokio::test]
async fn replicas_pin_grants_and_recheck_even_cached_selections() {
    let w = generic::read_only();
    let a = Arc::new(paired().offer(&w));
    let b = Arc::new(paired().offer(&w));
    assert_eq!(a.guidance(), b.guidance());
    let denied = paired().scoped_offer(&w, |_, _| false);
    assert_eq!(denied.load_limit(), 0);
    assert!(denied.guidance().is_empty());
    assert!(denied.names().is_empty());
    assert!(!a.guidance().contains("Save a memo"));
    assert!(!a.guidance().contains("Count words with"));
    assert!(!a.valid("memo_fixture_save", r#"{"title":"t","body":"b"}"#));
    for raw in [
        r#"{"id":"investigate_alert"}"#,
        r#"{"id":"memo_fixture/unknown"}"#,
        r#"{"id":"signals/signals","connection":"other"}"#,
    ] {
        assert!(!a.valid("load_skill", raw));
    }
    let host = Host::new(w);
    let args = json!({"id":MEMO});
    for offer in [&a, &b] {
        let defs = offer.tools(&host);
        let first = call(&defs, "load_skill", args.clone()).await.unwrap();
        assert!(first.as_text().unwrap().starts_with("Count the words"));
        let repeat = call(&defs, "load_skill", args.clone()).await.unwrap();
        assert_eq!(repeat.as_text(), Some("Guide already supplied."));
    }
    host.workspace
        .lock()
        .unwrap()
        .grants
        .0
        .retain(|g| g.plugin != "memo_fixture");
    assert!(call(&a.tools(&host), "load_skill", args).await.is_err());
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
    assert!(host.calls.lock().unwrap().is_empty());
    assert!(!paired().offer(&workspace()).guidance().contains(MEMO));
}

#[tokio::test]
async fn rig_loads_only_selected_guides_before_model_failure() {
    let w = generic::read_only();
    let host = Host::new(w.clone());
    let offer = Arc::new(paired().offer(&w));
    let check = offer.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let builder = openrouter::builder(
        "google/flash",
        Arc::new(openrouter::Budget::new(
            crate::limits::Policy::default().run().capped(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(90),
            true,
            Arc::default(),
        )),
        Some(&offer),
        move |request| {
            let mut seen = seen.lock().unwrap();
            seen.push(request);
            let reply = if seen.len() == 1 {
                Ok(batch(&[
                    ("load_skill", json!({"id":ALERT})),
                    ("load_skill", json!({"id":MEMO})),
                    ("load_skill", json!({"id":"signals/signals"})),
                    ("load_skill", json!({"id":ALERT})),
                ]))
            } else {
                Err(Failure::Model)
            };
            async move { reply }
        },
        Arc::new(OnceLock::new()),
        Arc::new(move |name, raw| check.validate(name, raw)),
    )
    .unwrap();
    let rig = offer
        .register(builder, Dispatch::Fake(host.clone()))
        .build();
    assert!(
        rig.prompt("Investigate")
            .tool_concurrency(1)
            .max_turns(3)
            .await
            .is_err()
    );
    let requests = requests.lock().unwrap();
    let initial = requests[0].to_string();
    assert_eq!(
        offered(&requests[0])
            .iter()
            .filter(|n| *n == "load_skill")
            .count(),
        1
    );
    assert!(initial.contains(ALERT) && initial.contains(MEMO));
    let next = requests[1].to_string();
    assert!(next.contains("196 tool calls"));
    for marker in [
        "Check firing monitors",
        "Identify the affected service",
        "Count the words in the selected",
    ] {
        assert!(!initial.contains(marker));
        assert_eq!(next.matches(marker).count(), 1);
    }
    assert!(!next.contains("Compare the latency spike"));
    assert!(host.calls.lock().unwrap().is_empty());
}

fn revised(body: &str, tool: &str) -> Result<Arc<Catalog>> {
    let (tools, mut manifest) = fixtures();
    let bundle = &mut manifest["plugins"][1];
    let skill = &mut bundle["skills"][0];
    skill["tools"][0]["name"] = json!(tool);
    skill["sha256"] = json!(format!("{:x}", Sha256::digest(body)));
    skill["bytes"] = json!(body.len());
    bundle["bodies"][MEMO] = json!(body);
    let parsed: skills::Bundle = serde_json::from_value(bundle.clone())?;
    bundle["revision"] = json!(parsed.revision()?);
    Ok(Arc::new(
        Catalog::parse(&tools)?.with_skills(&tools, &manifest.to_string())?,
    ))
}

#[tokio::test]
async fn read_only_guidance_omits_protected_references_and_bounds_total_input() {
    let w = generic::read_only();
    assert!(revised("example", "memo_fixture_missing").is_err());
    assert!(revised("example", "memo_fixture_save").is_err());
    let hidden = revised("Try memo_fixture_save.", "memo_fixture_count_words").unwrap();
    assert!(!hidden.offer(&w).guidance().contains(MEMO));
    let large = "x".repeat(32 * 1024);
    let cat = revised(&large, "memo_fixture_count_words").unwrap();
    let offer = Arc::new(cat.offer(&w));
    assert!(offer.guidance().len() < large.len() / 10);
    assert!(offer.guidance().contains(MEMO));
    let host = Host::new(w);
    let defs = offer.tools(&host);
    let load = |id| call(&defs, "load_skill", json!({"id":id}));
    assert!(
        load(MEMO)
            .await
            .unwrap()
            .as_text()
            .unwrap()
            .contains("exceeds")
    );
    for _ in 1..skills::MAX_LOADS {
        assert!(load(ALERT).await.is_ok());
    }
    assert!(load(ALERT).await.is_err());
}

/// Another hook's per-request patch, composed with the production pause hook.
struct Patch(Option<rig_agent::agent::RequestPatch>);

impl rig_agent::agent::AgentHook for Patch {
    async fn on_completion_call(
        &self,
        _: &rig_agent::agent::HookContext,
        _: rig_agent::agent::CompletionCallEvent<'_>,
    ) -> rig_agent::agent::CompletionCallAction {
        match &self.0 {
            Some(patch) => rig_agent::agent::CompletionCallAction::patch(patch.clone()),
            None => rig_agent::agent::CompletionCallAction::Continue,
        }
    }
}

fn example(name: &str) -> Value {
    let m: Value = serde_json::from_str(FIXTURES).unwrap();
    let tools = m["providers"].as_array().unwrap().iter();
    tools
        .flat_map(|p| p["tools"].as_array().unwrap())
        .find(|t| t["name"] == name)
        .unwrap()["example"]
        .clone()
}

/// Scripted Rig requests through the production selection hook. `resume`
/// drives the same agent through Rig's resume path instead of a prompt.
async fn scripted(
    offer: &Arc<Offer>,
    host: &Arc<Host>,
    replies: Vec<Value>,
    patch: Option<rig_agent::agent::RequestPatch>,
    resume: bool,
) -> (Vec<Value>, Vec<String>, bool) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let checked = Arc::new(Mutex::new(Vec::new()));
    let (seen, check, counted) = (requests.clone(), offer.clone(), checked.clone());
    let builder = openrouter::builder(
        "google/flash",
        Arc::new(openrouter::Budget::new(
            crate::limits::Policy::default().run().capped(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(90),
            true,
            Arc::default(),
        )),
        Some(offer),
        move |request| {
            let mut seen = seen.lock().unwrap();
            let turn = seen.len();
            seen.push(request);
            let mut reply = replies.get(turn).cloned().unwrap_or_else(text);
            if let Some(calls) = reply["choices"][0]["message"]["tool_calls"].as_array_mut() {
                for (i, c) in calls.iter_mut().enumerate() {
                    c["id"] = json!(format!("turn-{turn}-{i}"));
                }
            }
            async move { Ok(reply) }
        },
        Arc::new(OnceLock::new()),
        Arc::new(move |name, raw| {
            counted.lock().unwrap().push(name.to_owned());
            check.validate(name, raw)
        }),
    )
    .unwrap();
    let rig = offer
        .register(builder, Dispatch::Fake(host.clone()))
        .build();
    let pause = crate::agent::pause::Pause::new(Default::default());
    let ok = if resume {
        let run = rig_agent::AgentRun::new(rig_agent::completion::Message::user("Investigate"));
        rig.resume(run.max_turns(5))
            .add_hook(pause)
            .add_hook(Patch(patch))
            .tool_concurrency(1)
            .await
            .is_ok()
    } else {
        rig.prompt("Investigate")
            .add_hook(pause)
            .add_hook(Patch(patch))
            .tool_concurrency(1)
            .max_turns(5)
            .await
            .is_ok()
    };
    let requests = requests.lock().unwrap().clone();
    let checked = checked.lock().unwrap().clone();
    (requests, checked, ok)
}

#[tokio::test]
async fn oncall_loads_only_requested_guides_without_a_connector() {
    let mut w = workspace();
    w.grants.0.clear();
    let catalog = paired();
    let base = catalog.offer(&w);
    assert_eq!(base.load_limit(), 0);
    assert!(!catalog.probe().guidance().contains("builtin/oncall/"));
    let offer = Arc::new(base.with_oncall_skills());
    assert!(offer.names().is_empty());
    for name in ["triage", "sitrep", "handoff", "postmortem"] {
        let id = format!("builtin/oncall/{name}");
        assert!(offer.guidance().contains(&id));
        assert!(offer.valid(LOAD_SKILL, &json!({"id":id}).to_string()));
    }
    for id in [ALERT, "oncall/triage", "builtin/oncall/unknown"] {
        assert!(!offer.valid(LOAD_SKILL, &json!({"id":id}).to_string()));
    }

    let host = Host::new(w);
    let args = json!({"id":"builtin/oncall/triage"});
    let replies = vec![batch(&[(LOAD_SKILL, args.clone())])];
    let (requests, _, ok) = scripted(&offer, &host, replies, None, false).await;
    assert!(ok);
    assert_eq!(requests.len(), 2);
    assert!(requests[0].to_string().contains("builtin/oncall/triage"));
    assert!(!requests[0].to_string().contains("# Triage an alert"));
    let next = requests[1].to_string();
    assert!(next.contains("# Triage an alert"));
    assert!(!next.contains("# On-call handoff"));
    for request in &requests {
        let names = offered(request);
        assert!(names.iter().any(|name| name == LOAD_SKILL));
        assert!(
            names
                .iter()
                .all(|name| name == LOAD_SKILL || name == remote::SEARCH)
        );
    }
    let repeat = call(&offer.tools(&host), LOAD_SKILL, args).await.unwrap();
    assert_eq!(repeat.as_text(), Some("Guide already supplied."));
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn oncall_shares_the_provider_budget_and_preserves_grant_checks() {
    let w = generic::read_only();
    let catalog = paired();
    let offer = Arc::new(catalog.offer(&w).with_oncall_skills());
    let host = Host::new(w.clone());
    let defs = offer.tools(&host);
    for name in ["triage", "sitrep", "handoff", "postmortem"] {
        let args = json!({"id":format!("builtin/oncall/{name}")});
        let body = call(&defs, LOAD_SKILL, args).await.unwrap();
        assert!(body.as_text().unwrap().starts_with("# "));
    }
    let restored = Arc::new(catalog.offer(&w).with_oncall_skills());
    restored
        .restore_discovery(offer.discovery_state().unwrap())
        .unwrap();
    let defs = restored.tools(&host);
    let again = call(&defs, LOAD_SKILL, json!({"id":"builtin/oncall/sitrep"}))
        .await
        .unwrap();
    assert_eq!(again.as_text(), Some("Guide already supplied."));
    assert!(call(&defs, LOAD_SKILL, json!({"id":MEMO})).await.is_ok());
    assert!(call(&defs, LOAD_SKILL, json!({"id":ALERT})).await.is_err());
    assert!(host.calls.lock().unwrap().is_empty());

    let revoked = Host::new(w);
    revoked.workspace.lock().unwrap().grants.0.clear();
    assert!(
        call(&offer.tools(&revoked), LOAD_SKILL, json!({"id":MEMO}))
            .await
            .is_err()
    );
    assert_eq!(revoked.failure.get(), Some(&Failure::Revoked));
}

#[tokio::test]
async fn only_search_adds_plugin_operations_on_the_next_request() {
    let catalog = paired();
    let w = generic::read_only();
    let offer = Arc::new(catalog.offer(&w));
    let host = Host::new(w.clone());
    let tool = "memo_fixture_count_words";
    let replies = vec![
        batch(&[(LOAD_SKILL, json!({"id":MEMO}))]),
        batch(&[("find_tools", json!({"query":tool}))]),
        batch(&[(tool, json!({"text":"hello world"}))]),
    ];
    let (requests, _, ok) = scripted(&offer, &host, replies, None, false).await;
    assert!(ok);
    assert_eq!(requests.len(), 4);
    for (round, request) in requests.iter().enumerate() {
        let names = offered(request);
        assert!(names.iter().any(|name| name == remote::SEARCH));
        assert!(names.iter().any(|name| name == LOAD_SKILL));
        assert!(names.iter().all(|name| name != "memo_fixture_save"));
        assert_eq!(names.iter().any(|name| name == tool), round >= 2);
    }
    assert_eq!(host.calls.lock().unwrap().len(), 1);

    let fresh = Arc::new(catalog.offer(&w));
    let (requests, _, ok) = scripted(&fresh, &Host::new(w), vec![text()], None, false).await;
    assert!(ok);
    assert!(!offered(&requests[0]).iter().any(|name| name == tool));
}

#[tokio::test]
async fn hidden_or_guessed_operations_never_execute() {
    let w = generic::read_only();
    let logs = ("signals_search_logs", example("signals_search_logs"));
    for reply in [
        batch(&[(remote::SEARCH, json!({"query":logs.0})), logs.clone()]),
        batch(std::slice::from_ref(&logs)),
        batch(&[("signals_delete_monitor", json!({"id":1}))]),
    ] {
        let offer = Arc::new(paired().offer(&w));
        let host = Host::new(w.clone());
        assert!(offer.validate(logs.0, &logs.1.to_string()).is_some());
        let (requests, _, ok) = scripted(&offer, &host, vec![reply], None, false).await;
        assert!(!ok);
        assert_eq!(requests.len(), 1);
        assert!(!offered(&requests[0]).iter().any(|n| n == logs.0));
        assert!(host.calls.lock().unwrap().is_empty());
    }
}

const DISCOVERY_GUIDES: [(&str, &str); 4] = [
    ("README.md", include_str!("../../../../README.md")),
    (
        "docs/installation.md",
        include_str!("../../../../docs/installation.md"),
    ),
    ("docs/slack.md", include_str!("../../../../docs/slack.md")),
    (
        "tools.md",
        include_str!("../../../providers/openrouter/prompts/tools.md"),
    ),
];

fn names(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name)
        .any(|(at, _)| !text[..at].ends_with(word) && !text[at + name.len()..].starts_with(word))
}

#[test]
fn discovery_guides_name_live_tools_and_no_retired_ones() {
    let parity: Value = serde_json::from_str(include_str!(
        "../../../../packages/sdk/fixtures/tool-parity.json"
    ))
    .unwrap();
    let mut retired = parity["removed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| name.contains("connection"))
        .collect::<Vec<_>>();
    assert!(retired.contains(&"hoot_manage_connection"));
    let accepted = ["find_tools"];
    for alias in accepted.into_iter().chain(["hoot_find_mcp_tools"]) {
        assert_eq!(
            crate::agent::tool_alias(alias),
            Some(TOOL_SEARCH),
            "{alias}"
        );
    }
    retired.push("hoot_find_mcp_tools");
    for (path, text) in DISCOVERY_GUIDES {
        assert!(names(text, TOOL_SEARCH), "{path} must name {TOOL_SEARCH}");
        for name in &retired {
            assert!(!names(text, name), "{path} recommends retired {name}");
        }
    }
    for (path, text) in &DISCOVERY_GUIDES[1..3] {
        for alias in accepted {
            assert!(names(text, alias), "{path} must name the alias {alias}");
        }
        assert!(text.contains("**Connections**"), "{path}");
    }
    assert!(names(
        "use `hoot_manage_connection`",
        "hoot_manage_connection"
    ));
    assert!(!names("hoot_manage_connections", "hoot_manage_connection"));
}

#[tokio::test]
async fn an_allow_list_cannot_activate_an_undiscovered_operation() {
    use rig_agent::agent::RequestPatch;
    let w = generic::read_only();
    let offer = Arc::new(paired().offer(&w));
    let host = Host::new(w);
    let name = "signals_get_monitor";
    let patch = RequestPatch::new().active_tools(vec![name]);
    let replies = vec![batch(&[(name, example(name))])];
    let (requests, _, ok) = scripted(&offer, &host, replies, Some(patch), false).await;
    assert!(!ok);
    assert!(
        requests
            .iter()
            .all(|request| !offered(request).iter().any(|tool| tool == name))
    );
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_forced_choice_must_be_in_the_effective_selection() {
    use rig_agent::{agent::RequestPatch, completion::message::ToolChoice};
    let w = generic::read_only();
    let force = |name: &str| {
        let function_names = vec![ToolName::new(name).unwrap()];
        Some(RequestPatch::new().tool_choice(ToolChoice::Specific { function_names }))
    };
    let offer = Arc::new(paired().offer(&w));
    let host = Host::new(w.clone());
    let (requests, _, ok) =
        scripted(&offer, &host, vec![], force("signals_get_monitor"), false).await;
    assert!(!ok);
    assert!(requests.is_empty());
    assert!(host.calls.lock().unwrap().is_empty());

    let monitors = ("signals_list_monitors", example("signals_list_monitors"));
    for resume in [false, true] {
        let offer = Arc::new(paired().offer(&w));
        let host = Host::new(w.clone());
        call(
            &offer.tools(&host),
            remote::SEARCH,
            json!({"query":monitors.0}),
        )
        .await
        .unwrap();
        let replies = vec![batch(std::slice::from_ref(&monitors))];
        let patch = force(monitors.0);
        let (requests, checked, ok) = scripted(&offer, &host, replies, patch, resume).await;
        assert!(ok, "{resume}");
        assert_eq!(requests[0]["tool_choice"]["function"]["name"], monitors.0);
        assert_eq!(checked, [monitors.0]);
        assert_eq!(host.calls.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn restoring_guides_leaves_operations_search_only() {
    let catalog = paired();
    let w = generic::read_only();
    let offer = Arc::new(catalog.offer(&w));
    let host = Host::new(w.clone());
    call(&offer.tools(&host), LOAD_SKILL, json!({"id":MEMO}))
        .await
        .unwrap();
    let saved = offer.discovery_state().unwrap();
    let same = Arc::new(catalog.offer(&w));
    same.restore_discovery(saved.clone()).unwrap();
    let (requests, _, ok) = scripted(&same, &Host::new(w), vec![], None, true).await;
    assert!(ok);
    assert!(
        !offered(&requests[0])
            .iter()
            .any(|n| n == "memo_fixture_count_words")
    );
    // A grant revoked during the pause removes the tool and its guide.
    let revoked = Arc::new(catalog.offer(&workspace()));
    revoked.restore_discovery(saved).unwrap();
    assert!(!revoked.valid(LOAD_SKILL, &json!({"id":MEMO}).to_string()));
    let (requests, _, ok) = scripted(&revoked, &Host::new(workspace()), vec![], None, true).await;
    assert!(ok);
    let names = offered(&requests[0]);
    assert!(!names.iter().any(|n| n.starts_with("memo_fixture")));
}

#[tokio::test]
async fn cached_schemas_require_the_same_connection_and_dispatcher_grant() -> Result<()> {
    use crate::Access::{Read, Write};
    let archive: Value =
        serde_json::from_slice(include_bytes!("../../../../tests/fixtures/mcp.hoot"))?;
    let m = &archive["manifest.json"];
    let approved = crate::registry::dashboard::approval(m)?;
    let registry = broker::Registry::new(
        broker::manifest::parse(&m["access"].to_string())?,
        &broker::policy::parse(&approved.to_string())?,
    );
    registry.get("example")?;
    let tools = m["tools"].to_string();
    let manifest = json!({"version":1,"tools_sha256":format!("{:x}",Sha256::digest(&tools)),"plugins":[m["skills"]]});
    let access = Arc::new(registry);
    let release = crate::registry::Portable {
        access: access.clone(),
        planner: crate::plugins::Planner::new("example", archive["plugin.js"].as_str().unwrap()),
        digest: format!("{:x}", Sha256::digest(archive.to_string())),
        revision: 1,
    };
    let installed = [("example".to_owned(), Arc::new(release))].into();
    let catalog = Arc::new(
        Catalog::build(&tools, access, &installed)?.with_skills(&tools, &manifest.to_string())?,
    );
    let mut w = workspace();
    for (operation, cap) in [(Read, "example"), (Write, "execute")] {
        w.grants.0.push(crate::Grant {
            plugin: "example".into(),
            operation,
            connection: "shared".into(),
            approved: true,
            revision: 1,
            resource: json!({"gateway":"support"}),
            capabilities: vec![cap.into()],
        });
    }
    let cached = [(
        "example".into(),
        "shared".into(),
        json!({"name":"Gmail.SendEmail","description":"Send email","parameters":{"type":"object","properties":{},"additionalProperties":false}}),
    )];
    for mode in ["approved", "wrong_connection", "read_only"] {
        let mut live = w.clone();
        if mode == "wrong_connection" {
            for grant in &mut live.grants.0 {
                grant.connection = "different".into();
            }
        } else if mode == "read_only" {
            live.grants.0.retain(|g| g.operation != Write);
        }
        let offer = Arc::new(catalog.offer(&live));
        let server = rig_agent::tool::server::ToolServer::new()
            .retrieved_tools(
                remote::ACTIVE_LIMIT,
                remote::Index(offer.clone()),
                Default::default(),
            )
            .run();
        let host = Host::new(live);
        let _refresh = remote::Refresh::new(
            server.clone(),
            offer.clone(),
            Some(Dispatch::Fake(host.clone())),
            Default::default(),
            &cached,
        );
        assert!(server.tool_defs(None).await.unwrap().is_empty());
        let query = "send email";
        assert!(
            server
                .tool_defs(Some(query.into()))
                .await
                .unwrap()
                .is_empty()
        );
        call(&offer.tools(&host), remote::SEARCH, json!({"query":query})).await?;
        let defs = server.tool_defs(Some(query.into())).await.unwrap();
        if mode == "approved" {
            assert_eq!(defs.len(), 1);
            let alias = defs[0].name.as_str();
            assert!(alias.starts_with("mcp_example_gmail_sendemail_"));
            assert!(matches!(offer.validate(alias, "{}"), Some(Effect::Draft)));
            assert!(!offer.valid(alias, r#"{"name":"other"}"#));
            let invocation = offer.dispatcher(alias, "{}").unwrap();
            assert_eq!(invocation.tool, "example_call");
            assert_eq!(invocation.args, json!({"name":"Gmail.SendEmail"}));
        } else {
            assert!(defs.is_empty());
        }
        assert!(host.calls.lock().unwrap().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn rig_retrieves_bounded_matches_from_all_pages() -> Result<()> {
    use crate::Access::{Read, Write};
    let archive: Value =
        serde_json::from_slice(include_bytes!("../../../../tests/fixtures/mcp.hoot"))?;
    let m = &archive["manifest.json"];
    let approved = crate::registry::dashboard::approval(m)?;
    let registry = broker::Registry::new(
        broker::manifest::parse(&m["access"].to_string())?,
        &broker::policy::parse(&approved.to_string())?,
    );
    registry.get("example")?;
    let tools = m["tools"].to_string();
    let manifest = json!({"version":1,"tools_sha256":format!("{:x}",Sha256::digest(&tools)),"plugins":[m["skills"]]});
    let access = Arc::new(registry);
    let release = crate::registry::Portable {
        access: access.clone(),
        planner: crate::plugins::Planner::new("example", archive["plugin.js"].as_str().unwrap()),
        digest: format!("{:x}", Sha256::digest(archive.to_string())),
        revision: 1,
    };
    let installed = [("example".to_owned(), Arc::new(release))].into();
    let catalog = Arc::new(
        Catalog::build(&tools, access, &installed)?.with_skills(&tools, &manifest.to_string())?,
    );
    let mut w = workspace();
    for (operation, cap) in [(Read, "example"), (Write, "execute")] {
        w.grants.0.push(crate::Grant {
            plugin: "example".into(),
            operation,
            connection: "shared".into(),
            approved: true,
            revision: 1,
            resource: json!({"gateway":"support"}),
            capabilities: vec![cap.into()],
        });
    }
    let reads = broker::mcp::reads::Reads::default();
    let endpoint = "https://api.example.example/mcp/support";
    for page in 0..3 {
        let mut request = json!({"method":"tools/list","params":{}});
        let mut result = json!({"tools":[]});
        if page != 1 {
            result["tools"] = json!(
                (0..40)
                    .map(|i| json!({
                        "name": format!("monitor_{}", i + page * 40),
                        "description": "Monitor operations",
                        "inputSchema":{"type":"object"}
                    }))
                    .collect::<Vec<_>>()
            );
        }
        if page > 0 {
            request["params"]["cursor"] = json!(format!("page-{page}"));
        }
        if page < 2 {
            result["nextCursor"] = json!(format!("page-{}", page + 1));
        } else {
            result["tools"].as_array_mut().unwrap().push(json!({
                "name":"Gmail.SendEmail","description":"Send email","inputSchema":{"type":"object"}
            }));
        }
        reads.observe(
            &Default::default(),
            "example",
            endpoint,
            "shared",
            &request,
            &json!({"result":result}),
        );
        let metadata = reads.take_metadata("example");
        assert_eq!(metadata.is_some(), page == 2);
    }

    let offer = Arc::new(catalog.offer(&w));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let check = offer.clone();
    let host = Host::new(w);
    let seen = requests.clone();
    let dispatch = Dispatch::Fake(host.clone());
    let builder = openrouter::builder(
        "google/flash",
        Arc::new(openrouter::Budget::new(
            crate::limits::Policy::default().run().capped(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(90),
            true,
            Arc::default(),
        )),
        Some(&offer),
        move |request| {
            let mut seen = seen.lock().unwrap();
            let reply = if seen.is_empty() {
                batch(&[(remote::SEARCH, json!({"query":"send email"}))])
            } else {
                text()
            };
            seen.push(request);
            async move { Ok(reply) }
        },
        Arc::new(OnceLock::new()),
        Arc::new(move |name, raw| check.validate(name, raw)),
    )?;
    let rig = offer.register(builder, dispatch.clone()).build();
    let server = rig.tool_server_handle().clone();
    let _refresh = remote::Refresh::new(server.clone(), offer.clone(), Some(dispatch), reads, &[]);
    let count = server
        .toolset()
        .names()
        .filter(|n| n.starts_with("mcp_example_"))
        .count();
    assert_eq!(count, 81);
    assert!(
        server
            .tool_defs(None)
            .await
            .unwrap()
            .iter()
            .all(|item| !item.name.as_str().starts_with("mcp_example_"))
    );
    let pause = crate::agent::pause::Pause::new(Default::default());
    rig.prompt("Find a monitor")
        .add_hook(pause)
        .tool_concurrency(1)
        .max_turns(5)
        .await?;
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let first: Vec<_> = offered(&requests[0])
        .into_iter()
        .filter(|n| n.starts_with("mcp_example_"))
        .collect();
    assert!(first.is_empty());
    let next: Vec<_> = offered(&requests[1])
        .into_iter()
        .filter(|n| n.starts_with("mcp_example_"))
        .collect();
    assert!(next.len() <= remote::ACTIVE_LIMIT);
    let tool = next
        .iter()
        .find(|n| n.starts_with("mcp_example_gmail_sendemail_"))
        .expect("targeted search retrieves the last page");
    let call = offer.dispatcher(tool, "{}").unwrap();
    assert_eq!(call.tool, "example_call");
    assert_eq!(call.args, json!({"name":"Gmail.SendEmail"}));
    assert!(host.calls.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn imported_overlay_does_not_unlock_an_existing_shipped_guide() {
    let mut offer = paired().offer(&generic::read_only());
    assert!(offer.remote_selected.lock().unwrap().is_empty());
    let id = uuid::Uuid::new_v4();
    offer
        .imports
        .simulate_load(crate::mcp_skill_store::Snapshot {
            id,
            plugin_id: "memo_fixture".into(),
            uri: "skill://fixture/guide/SKILL.md".into(),
            name: "guide".into(),
            description: "Synthetic".into(),
            sha256: "c".repeat(64),
            bytes: 1,
            read_tool: "memo_fixture_count_words".into(),
            tool_revision: "fixture".into(),
        });
    assert!(offer.imported_used());
    assert!(offer.remote_selected.lock().unwrap().is_empty());
}
