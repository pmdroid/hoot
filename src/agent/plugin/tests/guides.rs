use super::*;

const BUNDLES: &str = include_str!(concat!(env!("OUT_DIR"), "/skill-fixtures.json"));
const ALERT: &str = "datadog/investigate_alert";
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
        "/plugins/0/bodies/datadog~1datadog",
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
        r#"{"id":"datadog/datadog","connection":"other"}"#,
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
            crate::limits::Policy::default().resolve("quick"),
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
                    ("load_skill", json!({"id":"datadog/datadog"})),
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
    assert!(next.contains("6 tool calls (6 reads, 6 local), 10 model requests"));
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
            crate::limits::Policy::default().resolve("quick"),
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
    let select = Some((rig.tool_server_handle().clone(), offer.clone()));
    let pause = crate::agent::pause::Pause::new(Default::default(), 5, select);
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

const ALERT_TOOLS: [&str; 3] = [
    "datadog_get_monitor",
    "datadog_list_alerting_monitors",
    "datadog_search_logs",
];

#[tokio::test]
async fn rig_activates_guide_operations_from_the_next_request() {
    let catalog = paired();
    let w = generic::read_only();
    let offer = Arc::new(catalog.offer(&w));
    let host = Host::new(w.clone());
    let replies = vec![
        batch(&[(LOAD_SKILL, json!({"id":ALERT}))]),
        batch(&[(LOAD_SKILL, json!({"id":MEMO}))]),
        batch(&[("memo_fixture_count_words", json!({"text":"hello world"}))]),
    ];
    let (requests, _, ok) = scripted(&offer, &host, replies, None, false).await;
    assert!(ok);
    assert_eq!(requests.len(), 4);
    let rounds: Vec<Vec<String>> = requests.iter().map(offered).collect();
    for names in &rounds {
        let unique: BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        // No discovery command, no unauthorized write, and no guide-free
        // operation is dropped.
        assert!(
            names
                .iter()
                .all(|n| n != "discover_tools" && n != "memo_fixture_save")
        );
        assert!(names.iter().any(|n| n == "datadog_list_monitors"));
        assert!(names.iter().any(|n| n == LOAD_SKILL));
        // Operations only the unloaded latency guide names stay hidden.
        assert!(names.iter().all(|n| n != "datadog_query_metrics"));
    }
    let has = |round: usize, name: &str| rounds[round].iter().any(|n| n == name);
    assert_eq!(rounds[0].len(), 2, "{:?}", rounds[0]);
    // Each guide expands the next request without dropping the previous one.
    for round in 1..4 {
        assert!(ALERT_TOOLS.iter().all(|name| has(round, name)), "{round}");
        assert_eq!(has(round, "memo_fixture_count_words"), round >= 2);
    }
    assert_eq!(rounds[3].len(), 6);
    let (before, after) = (
        requests[0]["tools"].to_string(),
        requests[3]["tools"].to_string(),
    );
    assert!(before.len() * 2 < after.len());
    assert_eq!(host.calls.lock().unwrap().len(), 1);
    // The selection belongs to this run only.
    let fresh = catalog.offer(&w);
    assert!(fresh.active("datadog_list_monitors"));
    assert!(ALERT_TOOLS.iter().all(|name| !fresh.active(name)));
}

#[tokio::test]
async fn hidden_or_guessed_operations_never_execute() {
    let w = generic::read_only();
    let logs = ("datadog_search_logs", example("datadog_search_logs"));
    for reply in [
        // A guide selected in the same batch only applies from the next request.
        batch(&[(LOAD_SKILL, json!({"id":ALERT})), logs.clone()]),
        batch(std::slice::from_ref(&logs)),
        batch(&[("datadog_delete_monitor", json!({"id":1}))]),
    ] {
        let offer = Arc::new(paired().offer(&w));
        let host = Host::new(w.clone());
        assert!(offer.validate(logs.0, &logs.1.to_string()).is_some());
        let (requests, _, ok) = scripted(&offer, &host, vec![reply], None, false).await;
        assert!(!ok);
        assert_eq!(requests.len(), 1);
        assert!(!offered(&requests[0]).iter().any(|n| n == logs.0));
        assert!(host.calls.lock().unwrap().is_empty());
        assert!(ALERT_TOOLS.iter().all(|name| !offer.active(name)));
    }
}

#[tokio::test]
async fn hook_allow_lists_intersect_for_advertising_and_dispatch() {
    use rig_agent::agent::RequestPatch;
    let w = generic::read_only();
    let monitors = ("datadog_list_monitors", example("datadog_list_monitors"));
    let hidden = ("datadog_get_monitor", example("datadog_get_monitor"));
    let cases = [
        // Overlap: the other hook allows one hidden and one active tool.
        (
            vec![LOAD_SKILL, monitors.0, hidden.0],
            monitors.clone(),
            true,
        ),
        // Disjoint: nothing is advertised and a guessed name cannot run.
        (vec![hidden.0], hidden.clone(), false),
    ];
    for (allow, (name, args), runs) in cases {
        let offer = Arc::new(paired().offer(&w));
        let host = Host::new(w.clone());
        let patch = RequestPatch::new().active_tools(allow);
        let replies = vec![batch(&[(name, args)])];
        let (requests, _, ok) = scripted(&offer, &host, replies, Some(patch), false).await;
        let names = offered(&requests[0]);
        let expected: &[&str] = if runs { &[monitors.0, LOAD_SKILL] } else { &[] };
        assert_eq!(names, expected);
        assert_eq!(ok, runs);
        assert_eq!(host.calls.lock().unwrap().len(), usize::from(runs));
    }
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
        scripted(&offer, &host, vec![], force("datadog_get_monitor"), false).await;
    assert!(!ok);
    assert!(requests.is_empty());
    assert!(host.calls.lock().unwrap().is_empty());

    let monitors = ("datadog_list_monitors", example("datadog_list_monitors"));
    for resume in [false, true] {
        let offer = Arc::new(paired().offer(&w));
        let host = Host::new(w.clone());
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
async fn a_restored_selection_follows_the_live_scope() {
    let catalog = paired();
    let w = generic::read_only();
    let offer = Arc::new(catalog.offer(&w));
    let host = Host::new(w.clone());
    call(&offer.tools(&host), LOAD_SKILL, json!({"id":MEMO}))
        .await
        .unwrap();
    assert!(offer.active("memo_fixture_count_words"));
    let saved = offer.discovery_state().unwrap();
    // Resuming with the same grants keeps the selection.
    let same = Arc::new(catalog.offer(&w));
    same.restore_discovery(saved.clone()).unwrap();
    let (requests, _, ok) = scripted(&same, &Host::new(w), vec![], None, true).await;
    assert!(ok);
    assert!(
        offered(&requests[0])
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
    assert!(
        ALERT_TOOLS
            .iter()
            .all(|name| !names.iter().any(|n| n == name))
    );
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
        // A route that ran earlier in the thread, as the host recorded it.
        let used = [
            (
                "other".to_owned(),
                "example_call → Gmail.SendEmail".to_owned(),
            ),
            (
                "example".to_owned(),
                "example_call → Gmail.SendEmail".to_owned(),
            ),
        ];
        let _refresh = remote::Refresh::new(
            server.clone(),
            offer.clone(),
            Some(Dispatch::Fake(host.clone())),
            Default::default(),
            &cached,
            &used,
        );
        assert!(server.tool_defs(None).await.unwrap().is_empty());
        // The follow-up shares no words with the tool, yet keeps it offered.
        let followup = server
            .tool_defs(Some("and the other thread?".into()))
            .await
            .unwrap();
        let defs = server.tool_defs(Some("send email".into())).await.unwrap();
        assert_eq!(
            followup.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>()
        );
        if mode == "approved" {
            assert_eq!(defs.len(), 1);
            let alias = defs[0].name.as_str();
            assert!(alias.starts_with("mcp_example_gmail_sendemail_"));
            // A revalidated cached route is callable on the next user turn.
            assert!(offer.active(alias));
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
            crate::limits::Policy::default().resolve("quick"),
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
    let _refresh = remote::Refresh::new(
        server.clone(),
        offer.clone(),
        Some(dispatch),
        reads,
        &[],
        &[],
    );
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
    let pause =
        crate::agent::pause::Pause::new(Default::default(), 5, Some((server, offer.clone())));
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
    assert_eq!(first.len(), remote::ACTIVE_LIMIT);
    assert!(first.iter().all(|n| n.starts_with("mcp_example_monitor_")));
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
    assert!(!offer.active("memo_fixture_count_words"));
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
    assert!(!offer.active("memo_fixture_count_words"));
}
