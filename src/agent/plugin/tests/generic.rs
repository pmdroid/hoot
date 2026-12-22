//! The generic path end to end with `packages/sdk/fixtures/memo`, a plugin
//! that no Rust code names. build.rs bundles it, tools-build.ts advertises
//! it, and these tests call, deny and confirm it through the host.
use super::*;
use crate::tools::Invocation;

/// The fixture manifest with the memo plugin, as the SDK generated it.
fn memo() -> Value {
    let mut m = manifest();
    let all: Value = serde_json::from_str(FIXTURES).unwrap();
    let memo = all["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "memo_fixture")
        .unwrap()
        .clone();
    m["providers"].as_array_mut().unwrap().push(memo);
    m
}

fn memo_tool<'a>(m: &'a mut Value, name: &str) -> &'a mut Value {
    tools_of(m, "memo_fixture")
        .iter_mut()
        .find(|t| t["name"] == name)
        .unwrap()
}

/// Whether the generic host accepts `raw` for a memo or GraphQL fixture tool,
/// for the argument cases shared with the SDK in
/// `packages/sdk/fixtures/tool-cases.json`.
pub(crate) fn accepts(name: &str, raw: &str) -> bool {
    // `with_tally` starts from the base workspace, which already holds the
    // GraphQL fixture read and write grants (see `super::granted`).
    catalog(&memo()).offer(&with_tally()).valid(name, raw)
}

/// One approved grant of the memo fixture on the `shared` connection.
fn memo_grant(operation: crate::Access, caps: &[&str]) -> crate::Grant {
    crate::Grant {
        plugin: "memo_fixture".into(),
        connection: "shared".into(),
        operation,
        resource: json!({}),
        capabilities: caps.iter().map(|c| (*c).to_owned()).collect(),
        revision: 1,
        approved: true,
    }
}

/// The base workspace with approved memo read and write grants naming `caps`.
fn granted_memo(caps: &[&str]) -> Workspace {
    let mut w = workspace();
    w.grants.0.push(memo_grant(crate::Access::Read, caps));
    w.grants.0.push(memo_grant(crate::Access::Write, caps));
    w
}

/// The memo fixture granted for reads and writes, without `memo_tally`.
fn live() -> Workspace {
    granted_memo(&["memo"])
}

/// The memo grants also name `memo_tally`.
fn with_tally() -> Workspace {
    granted_memo(&["memo", "memo_tally"])
}

/// Only the memo read grant.
pub(super) fn read_only() -> Workspace {
    let mut w = workspace();
    w.grants.0.push(memo_grant(crate::Access::Read, &["memo"]));
    w
}

/// Run a tool through the Rig definition and the fake host.
async fn run(
    offer: &Arc<Offer>,
    live: Workspace,
    name: &str,
    args: Value,
) -> (Arc<Host>, Result<Value, ToolExecutionError>) {
    let host = Host::new(live);
    let result = call(&offer.tools(&host), name, args)
        .await
        .map(|out| serde_json::from_str(out.as_text().unwrap_or("null")).unwrap_or(Value::Null));
    (host, result)
}

fn invocation(host: &Host) -> Invocation {
    serde_json::from_str(host.calls.lock().unwrap().last().unwrap()).unwrap()
}

#[tokio::test]
async fn a_typescript_only_plugin_is_advertised_with_its_guidance() {
    let catalog = catalog(&memo());
    // Registered by build.rs from packages/sdk/fixtures/memo alone.
    assert!(bundle("memo_fixture").is_some());
    // Without a memo grant none of its tools is offered.
    let offer = catalog.offer(&workspace());
    assert!(
        names(&offer)
            .iter()
            .all(|n| !n.starts_with("memo_fixture_"))
    );
    assert!(!offer.guidance().contains("Memo fixture"));

    let offer = Arc::new(catalog.offer(&live()));
    let offered = names(&offer);
    assert!(offered.contains("memo_fixture_count_words"));
    assert!(offered.contains("memo_fixture_save"));
    // Its extra capability is missing, so this tool is not offered.
    assert!(!offered.contains("memo_fixture_tally"));
    assert!(offer.guidance().contains("- Memo fixture: Count words"));
    assert!(
        offer
            .guidance()
            .contains("Save a memo only on an explicit request")
    );

    let host = Host::new(live());
    let defs: std::collections::BTreeMap<_, _> = offer
        .tools(&host)
        .iter()
        .map(|t| (t.name().as_str().to_owned(), t.definition()))
        .collect();
    let count = &defs["memo_fixture_count_words"];
    assert_eq!(count.annotations.read_only_hint, Some(true));
    assert_eq!(count.parameters["required"], json!(["text"]));
    assert_eq!(
        defs["memo_fixture_save"].annotations.read_only_hint,
        Some(false)
    );

    // A grant naming the extra capability offers the narrower tool.
    let offer = catalog.offer(&with_tally());
    assert!(names(&offer).contains("memo_fixture_tally"));
    // A read grant alone offers reads without write tools or guidance.
    let offer = catalog.offer(&read_only());
    assert!(names(&offer).contains("memo_fixture_count_words"));
    assert!(!names(&offer).contains("memo_fixture_save"));
    assert!(!offer.guidance().contains("Save a memo"));
    // Another plugin's grant naming the capability never satisfies it.
    let mut other = live();
    other.grants.0[0].capabilities.push("memo_tally".into());
    assert_ne!(other.grants.0[0].plugin, "memo_fixture");
    assert!(!names(&catalog.offer(&other)).contains("memo_fixture_tally"));
}

#[tokio::test]
async fn a_read_runs_the_bundle_and_records_a_versioned_invocation() {
    let catalog = catalog(&memo());
    let offer = Arc::new(catalog.offer(&live()));
    let args = json!({"text":"checkout latency rose"});
    let (host, result) = run(&offer, live(), "memo_fixture_count_words", args.clone()).await;
    assert_eq!(result.unwrap(), json!({"words":3,"longest":"checkout"}));
    let recorded = invocation(&host);
    assert_eq!(
        recorded,
        Invocation {
            version: crate::tools::INVOCATION_VERSION,
            plugin: "memo_fixture".into(),
            revision: catalog.revision().into(),
            tool: "memo_fixture_count_words".into(),
            operation: "count".into(),
            connection: Some("shared".into()),
            args,
            capabilities: vec!["memo".into()],
            writes: false,
        }
    );
    // The stored record round-trips through the Action that proposals use.
    let action = Action::Plugin(recorded.clone());
    let stored: Action = serde_json::from_value(serde_json::to_value(&action).unwrap()).unwrap();
    assert!(stored.valid() && !stored.preview() && stored.provider() == "plugin");
    // The same invocation replays on another instance of the same build.
    let other = Arc::new(Catalog::parse(&memo().to_string()).unwrap());
    let replay = other.execute(&recorded, &live(), None).await.unwrap();
    assert_eq!(replay.data, json!({"words":3,"longest":"checkout"}));
    assert!(replay.link.is_empty());
}

#[tokio::test]
async fn invalid_arguments_and_missing_capabilities_are_denied() {
    let offer = Arc::new(catalog(&memo()).offer(&with_tally()));
    for args in [
        json!({"text":""}),
        json!({"text":"x".repeat(501)}),
        json!({"text":"x","extra":1}),
        json!({"text":5}),
        json!({}),
    ] {
        let (host, result) = run(&offer, with_tally(), "memo_fixture_count_words", args).await;
        assert!(result.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    // Offered with memo_tally, then the grant loses it before the call.
    let (host, result) = run(&offer, live(), "memo_fixture_tally", json!({"text":"a b"})).await;
    assert!(result.is_err());
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
}

#[tokio::test]
async fn results_outside_the_declared_output_schema_are_refused() {
    let mut m = memo();
    memo_tool(&mut m, "memo_fixture_count_words")["output"]["properties"]["words"]["maximum"] =
        json!(2);
    let catalog = catalog(&m);
    let offer = Arc::new(catalog.offer(&live()));
    let (_, ok) = run(
        &offer,
        live(),
        "memo_fixture_count_words",
        json!({"text":"a b"}),
    )
    .await;
    assert_eq!(ok.unwrap()["words"], 2);
    let (_, too_many) = run(
        &offer,
        live(),
        "memo_fixture_count_words",
        json!({"text":"a b c"}),
    )
    .await;
    assert!(too_many.is_err());
}

#[tokio::test]
async fn a_write_is_drafted_and_only_commits_the_confirmed_target() {
    let catalog = catalog(&memo());
    let offer = Arc::new(catalog.offer(&live()));
    let args = json!({"title":"Deploy","body":"Rolled back at 14:05."});
    let (host, draft) = run(&offer, live(), "memo_fixture_save", args).await;
    let draft = draft.unwrap();
    assert_eq!(
        draft,
        json!({"summary":"Save memo “Deploy” with 4 words","data":{"title":"Deploy","words":4}})
    );
    let call = invocation(&host);
    assert!(call.writes && Action::Plugin(call.clone()).preview());

    // Confirmation repeats the preview, which must match the stored target,
    // then commits once with it.
    let live = live();
    let fresh = catalog.execute(&call, &live, None).await.unwrap();
    assert_eq!(fresh.data, draft);
    let done = catalog.execute(&call, &live, Some(&draft)).await.unwrap();
    assert_eq!(done.data, json!({"saved":true,"title":"Deploy"}));

    // An approved legacy name in a stored proposal still confirms.
    let legacy = Invocation {
        tool: "memo_fixture_store".into(),
        ..call.clone()
    };
    assert!(catalog.execute(&legacy, &live, Some(&draft)).await.is_ok());
}

#[tokio::test]
async fn replays_and_confirmations_are_checked_again() {
    let catalog = catalog(&memo());
    let offer = Arc::new(catalog.offer(&live()));
    let args = json!({"title":"Deploy","body":"Rolled back."});
    let (host, draft) = run(&offer, live(), "memo_fixture_save", args).await;
    let (call, draft) = (invocation(&host), draft.unwrap());
    let live = live();
    let denied = |c: &Invocation, w: Workspace, commit: Option<Value>| {
        let catalog = catalog.clone();
        let c = c.clone();
        async move { catalog.execute(&c, &w, commit.as_ref()).await.err() }
    };
    // The memo grants are revoked before confirmation.
    let mut paused = live.clone();
    paused.grants.0.retain(|g| g.plugin != "memo_fixture");
    let tampered: [(&str, Invocation); 8] = [
        (
            "other revision",
            Invocation {
                revision: "0".repeat(64),
                ..call.clone()
            },
        ),
        (
            "unknown tool",
            Invocation {
                tool: "memo_fixture_delete".into(),
                ..call.clone()
            },
        ),
        (
            "other operation",
            Invocation {
                operation: "count".into(),
                ..call.clone()
            },
        ),
        (
            "read access",
            Invocation {
                writes: false,
                ..call.clone()
            },
        ),
        (
            "widened capabilities",
            Invocation {
                capabilities: vec!["memo".into(), "memo_tally".into()],
                ..call.clone()
            },
        ),
        (
            "another connection",
            Invocation {
                connection: Some("other".into()),
                ..call.clone()
            },
        ),
        (
            "invalid args",
            Invocation {
                args: json!({"title":"","body":"x"}),
                ..call.clone()
            },
        ),
        (
            "future version",
            Invocation {
                version: 2,
                ..call.clone()
            },
        ),
    ];
    for (label, c) in tampered {
        assert_eq!(
            denied(&c, live.clone(), Some(draft.clone())).await,
            Some(Failure::Revoked),
            "{label}"
        );
    }
    // Access revoked between the draft and the confirmation.
    assert_eq!(
        denied(&call, paused, Some(draft.clone())).await,
        Some(Failure::Revoked)
    );
    // A commit needs the stored draft's data.
    assert_eq!(
        denied(&call, live.clone(), Some(json!({}))).await,
        Some(Failure::Revoked)
    );
    // A read can never commit.
    let read = Invocation {
        tool: "memo_fixture_count_words".into(),
        operation: "count".into(),
        args: json!({"text":"a"}),
        writes: false,
        ..call.clone()
    };
    assert!(denied(&read, live.clone(), None).await.is_none());
    assert_eq!(
        denied(&read, live.clone(), Some(draft)).await,
        Some(Failure::Revoked)
    );
    // A build with a changed manifest refuses proposals from the old one.
    let mut changed = memo();
    let provider = changed["providers"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["id"] == "memo_fixture")
        .unwrap();
    provider["description"] = json!("Changed fixture description.");
    let newer = Catalog::parse(&changed.to_string()).unwrap();
    assert_ne!(newer.revision(), catalog.revision());
    assert_eq!(
        newer.execute(&call, &live, None).await.err(),
        Some(Failure::Revoked)
    );
}

#[test]
fn generic_declarations_fail_closed() {
    catalog(&memo());
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 7] = [
        ("missing output schema", |m| {
            memo_tool(m, "memo_fixture_save")
                .as_object_mut()
                .unwrap()
                .remove("output");
        }),
        ("non-strict output", |m| {
            memo_tool(m, "memo_fixture_save")["output"]["additionalProperties"] = json!(true)
        }),
        ("unbounded output array", |m| {
            memo_tool(m, "memo_fixture_save")["output"]["properties"]["title"] =
                json!({"type":"array","items":{"type":"string"}})
        }),
        ("unsupported output keyword", |m| {
            memo_tool(m, "memo_fixture_save")["output"]["properties"]["title"]["format"] =
                json!("uri")
        }),
        ("capability that bypasses grants", |m| {
            memo_tool(m, "memo_fixture_save")["capabilities"] = json!(["always"])
        }),
        ("unknown access mode", |m| {
            memo_tool(m, "memo_fixture_save")["access"] = json!("delete")
        }),
        ("operation the planner does not list", |m| {
            memo_tool(m, "memo_fixture_save")["operation"] = json!("archive")
        }),
    ];
    for (label, edit) in cases {
        let mut m = memo();
        edit(&mut m);
        assert!(Catalog::parse(&m.to_string()).is_err(), "{label}");
    }
}

#[tokio::test]
async fn the_model_receives_the_fixture_tools_through_rig() {
    let ask = |replies| {
        exchange_in(
            &["memo_fixture_count_words", "memo_fixture_save"],
            live(),
            "Count words",
            catalog(&memo()),
            true,
            replies,
        )
    };
    let (requests, result) = ask(vec![text()]).await;
    assert_eq!(result.unwrap().text, "Done.");
    let names = offered(&requests[0]);
    assert_eq!(
        names
            .iter()
            .filter(|n| *n == "memo_fixture_count_words")
            .count(),
        1
    );
    assert!(names.iter().any(|n| n == "memo_fixture_save"));
    assert!(requests[0].to_string().contains("- Memo fixture: "));

    // A valid call passes batch validation and reaches the worker, whose live
    // policy check fails offline: the run ends as revoked, nothing runs.
    let valid = batch(&[("memo_fixture_count_words", json!({"text":"a b"}))]);
    let (requests, result) = ask(vec![valid, text()]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Revoked));
}

/// `packages/sdk/fixtures/invocation.json` is the shared contract example.
#[test]
fn the_sdk_invocation_example_is_a_host_invocation() {
    let text = include_str!("../../../../packages/sdk/fixtures/invocation.json");
    let parsed: Invocation = serde_json::from_str(text).unwrap();
    assert!(parsed.valid());
    assert_eq!(parsed.version, crate::tools::INVOCATION_VERSION);
    let mut extra: Value = serde_json::from_str(text).unwrap();
    extra["code"] = json!("x");
    assert!(serde_json::from_value::<Invocation>(extra).is_err());
}

/// Moved from the retired GitHub plugin tests: grant changes between the
/// offer and the call, and a grant whose bundle is gone.
#[tokio::test]
async fn access_revoked_after_the_offer_is_terminal_on_any_instance() {
    let offer = Arc::new(catalog(&memo()).offer(&live()));
    for revoked in [workspace(), {
        let mut w = live();
        w.grants.0.iter_mut().for_each(|g| g.approved = false);
        w.for_channel()
    }] {
        let (host, result) = run(
            &offer,
            revoked,
            "memo_fixture_count_words",
            json!({"text":"a b"}),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(host.failure.get(), Some(&Failure::Revoked));
        assert!(host.calls.lock().unwrap().is_empty());
    }
}

#[test]
fn an_absent_bundle_never_offers_source_access() {
    let memo_names = |offer: &Offer| {
        names(offer)
            .into_iter()
            .filter(|n| n.starts_with("memo_fixture_"))
            .count()
    };
    assert!(memo_names(&catalog(&memo()).offer(&live())) > 0);
    // A live grant for a plugin missing from the manifest offers nothing.
    let offer = super::catalog(&manifest()).offer(&live());
    assert_eq!(memo_names(&offer), 0);
    assert!(!offer.guidance().contains("Memo fixture"));
}
