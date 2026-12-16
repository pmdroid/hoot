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

#[tokio::test]
async fn rig_offers_every_authorized_operation_on_every_turn() {
    let w = generic::read_only();
    let offer = Arc::new(paired().offer(&w));
    let host = Host::new(w);
    let check = offer.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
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
            let turn = seen.len();
            seen.push(request);
            let mut reply = match turn {
                0 => batch(&[(LOAD_SKILL, json!({"id":ALERT}))]),
                1 => batch(&[
                    (LOAD_SKILL, json!({"id":"datadog/analyze_latency"})),
                    (LOAD_SKILL, json!({"id":"datadog/datadog"})),
                    (LOAD_SKILL, json!({"id":MEMO})),
                ]),
                2 => batch(&[("memo_fixture_count_words", json!({"text":"hello world"}))]),
                _ => text(),
            };
            if let Some(calls) = reply["choices"][0]["message"]["tool_calls"].as_array_mut() {
                for (i, c) in calls.iter_mut().enumerate() {
                    c["id"] = json!(format!("turn-{turn}-{i}"));
                }
            }
            async move { Ok(reply) }
        },
        Arc::new(OnceLock::new()),
        Arc::new(move |name, raw| check.validate(name, raw)),
    )
    .unwrap();
    let rig = offer
        .register(builder, Dispatch::Fake(host.clone()))
        .build();
    let result = rig
        .prompt("Investigate")
        .tool_concurrency(1)
        .max_turns(5)
        .await;
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(result.is_ok());
    for request in requests.iter() {
        let names = offered(request);
        assert!(
            !names
                .iter()
                .any(|n| n == "discover_tools" || n == "memo_fixture_save")
        );
        for name in DATADOG.into_iter().chain(["memo_fixture_count_words"]) {
            assert_eq!(names.iter().filter(|n| *n == name).count(), 1);
        }
    }
    assert_eq!(host.calls.lock().unwrap().len(), 1);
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
        json!({"name":"Gmail.SendEmail","parameters":{"type":"object","properties":{},"additionalProperties":false}}),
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
        let server = rig::tool::server::ToolServer::new().run();
        let host = Host::new(live);
        let _refresh = remote::Refresh::new(
            server.clone(),
            offer.clone(),
            Some(Dispatch::Fake(host.clone())),
            Default::default(),
            &cached,
        );
        let defs = server.tool_defs(None).await.unwrap();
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
