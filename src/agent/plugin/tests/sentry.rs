//! The bundled Sentry declarations from `plugins/sentry/tools.ts`, as the
//! model sees them and as the host accepts and dispatches their calls.
use super::*;

const SHARED: [&str; 10] = [
    "sentry_get_release",
    "sentry_list_deploys",
    "sentry_get_issue",
    "sentry_list_environments",
    "sentry_list_projects",
    "sentry_list_releases",
    "sentry_search_events",
    "sentry_search_events_range",
    "sentry_list_releases_range",
    "sentry_get_stack_trace",
];

fn bundled() -> Arc<Catalog> {
    Arc::new(Catalog::bundled().unwrap())
}

/// A channel with only Sentry connected.
fn sentry(project_id: &str) -> Workspace {
    let mut w = workspace();
    w.linear_scope.clear();
    w.linear_writes = false;
    w.datadog_site.clear();
    w.org = "acme".into();
    w.project = "api".into();
    w.project_id = project_id.into();
    w.environment = "production".into();
    if project_id == "*" {
        w.org = "*".into();
        w.project = "*".into();
        w.environment = "*".into();
    }
    granted(w)
}

fn fixed() -> Workspace {
    sentry("42")
}

fn all() -> Workspace {
    sentry(crate::Source::ALL)
}

fn with(extra: &str) -> BTreeSet<&str> {
    SHARED.iter().copied().chain([extra]).collect()
}

fn definition(tools: &[DynamicTool], name: &str) -> rig_agent::completion::ToolDefinition {
    tools
        .iter()
        .find(|t| t.name().as_str() == name)
        .unwrap()
        .definition()
}

#[test]
fn restricted_and_all_project_grants_get_distinct_issue_lookups() {
    let catalog = bundled();
    assert!(catalog.migrated("sentry"));
    assert_eq!(names(&catalog.offer(&fixed())), with("sentry_list_issues"));
    assert_eq!(
        names(&catalog.offer(&all())),
        with("sentry_list_project_issues")
    );

    // Disconnected or never approved: no Sentry tool and no Sentry guidance.
    let offer = catalog.offer(&sentry(""));
    assert!(offer.names().is_empty() && offer.guidance().is_empty());

    // The model check has no dependency on an installed provider.
    assert_eq!(names(&catalog.probe()), BTreeSet::from(["hoot_probe"]));
}

#[test]
fn the_model_gets_declared_descriptions_schemas_and_one_guidance_block() {
    let host = Host::new(all());
    let offer = Arc::new(bundled().offer(&all()));
    let tools = offer.tools(&host);
    for name in with("sentry_list_project_issues") {
        let def = definition(&tools, name);
        assert!(def.description.contains("Example arguments: {"), "{name}");
        assert_eq!(
            def.parameters["additionalProperties"],
            json!(false),
            "{name}"
        );
        assert_eq!(def.annotations.read_only_hint, Some(true), "{name}");
    }
    let issues = definition(&tools, "sentry_list_project_issues");
    assert_eq!(
        issues.parameters["required"],
        json!(["project", "environment", "minutes"])
    );
    assert_eq!(
        issues.parameters["properties"]["minutes"]["maximum"],
        json!(60)
    );
    let stack = definition(&tools, "sentry_get_stack_trace");
    assert!(stack.description.contains("same sentry_search_events row"));
    let releases = definition(&tools, "sentry_list_releases");
    assert!(releases.description.contains("project-wide"));
    assert!(
        releases.parameters["properties"]
            .get("environment")
            .is_none()
    );

    let guidance = offer.guidance();
    assert_eq!(guidance.matches("- sentry/sentry: ").count(), 1);
    assert!(guidance.contains("sentry/by_project"));
    assert!(!guidance.contains("sentry/fixed"));
    // Approved scope stays in the host, never in prompt prose.
    assert!(!guidance.contains("acme") && !guidance.contains("production"));

    let fixed_tools = Arc::new(bundled().offer(&fixed())).tools(&Host::new(fixed()));
    let recent = definition(&fixed_tools, "sentry_list_issues");
    assert_eq!(recent.parameters["required"], json!(["minutes"]));
    assert_eq!(
        recent.parameters["properties"].as_object().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn valid_calls_produce_versioned_broker_invocations() {
    let host = Host::new(fixed());
    let tools = Arc::new(bundled().offer(&fixed())).tools(&host);
    call(&tools, "sentry_list_issues", json!({"minutes":30}))
        .await
        .unwrap();
    let pair = json!({"issue_id":"4512345678","event_id":"0123456789abcdef0123456789abcdef"});
    call(&tools, "sentry_get_stack_trace", pair).await.unwrap();
    call(&tools, "sentry_list_releases", json!({"minutes":1440}))
        .await
        .unwrap();
    let calls = host.calls.lock().unwrap().clone();
    for (wire, operation) in calls.iter().zip(["issues", "stack", "releases"]) {
        let i: Invocation = serde_json::from_str(wire).unwrap();
        assert_eq!(i.operation, operation);
        assert_eq!(i.connection.as_deref(), Some("shared"));
    }

    let host = Host::new(all());
    let tools = Arc::new(bundled().offer(&all())).tools(&host);
    let args = json!({"project":"acme/api","environment":"production","minutes":15});
    call(&tools, "sentry_list_project_issues", args)
        .await
        .unwrap();
    let page = json!({"query":"api","after":"25:1"});
    call(&tools, "sentry_list_projects", page).await.unwrap();
    let calls = host.calls.lock().unwrap().clone();
    assert_eq!(
        serde_json::from_str::<Invocation>(&calls[0]).unwrap().args["minutes"],
        15
    );
    assert_eq!(
        serde_json::from_str::<Invocation>(&calls[1]).unwrap().args["after"],
        "25:1"
    );
}

#[tokio::test]
async fn invalid_sentry_calls_never_reach_the_host() {
    let fixed_offer = Arc::new(bundled().offer(&fixed()));
    let all_offer = Arc::new(bundled().offer(&all()));
    let cases = [
        (true, "sentry_list_issues", json!({"minutes":61})),
        (true, "sentry_list_issues", json!({"minutes":0})),
        (
            true,
            "sentry_list_issues",
            json!({"minutes":5,"project":"acme/api"}),
        ),
        (
            true,
            "sentry_get_stack_trace",
            json!({"issue_id":"1","event_id":"../other"}),
        ),
        (true, "sentry_get_issue", json!({"issue_id":"API-1A3"})),
        (
            true,
            "sentry_search_events",
            json!({"query":"is:unresolved","minutes":5}),
        ),
        (true, "sentry_list_releases", json!({"minutes":43201})),
        (
            false,
            "sentry_list_project_issues",
            json!({"project":"api","environment":"production","minutes":5}),
        ),
        (
            false,
            "sentry_list_project_issues",
            json!({"project":"acme/api","minutes":5}),
        ),
        (false, "sentry_list_projects", json!({"after":"next"})),
    ];
    for (is_fixed, name, args) in cases {
        let (offer, live) = if is_fixed {
            (&fixed_offer, fixed())
        } else {
            (&all_offer, all())
        };
        assert!(!offer.valid(name, &args.to_string()), "{name} {args}");
        let host = Host::new(live);
        assert!(call(&offer.tools(&host), name, args).await.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    // A name from the other grant is not offered, so it never validates.
    let explicit = r#"{"project":"acme/api","environment":"production","minutes":5}"#;
    assert!(!fixed_offer.valid("sentry_list_project_issues", explicit));
    assert!(!all_offer.valid("sentry_list_issues", r#"{"minutes":5}"#));
}

#[tokio::test]
async fn a_changed_or_revoked_grant_between_offer_and_call_is_terminal() {
    // Another replica may run the call. It rechecks the channel's live scope
    // before the host reads anything.
    let offer = Arc::new(bundled().offer(&all()));
    for live in [fixed(), sentry("")] {
        let host = Host::new(live);
        let tools = offer.tools(&host);
        let args = json!({"project":"acme/api","environment":"production","minutes":5});
        assert!(
            call(&tools, "sentry_list_project_issues", args)
                .await
                .is_err()
        );
        assert_eq!(host.failure.get(), Some(&Failure::Revoked));
        assert!(host.calls.lock().unwrap().is_empty());
    }
    let offer = Arc::new(bundled().offer(&fixed()));
    let host = Host::new(all());
    let tools = offer.tools(&host);
    assert!(
        call(&tools, "sentry_list_issues", json!({"minutes":5}))
            .await
            .is_err()
    );
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
    // Discovery continues from a cursor while the grant still holds.
    let host = Host::new(fixed());
    let page = json!({"after":"25:1"});
    call(&offer.tools(&host), "sentry_list_projects", page)
        .await
        .unwrap();
}
#[test]
fn fixed_command_only() {
    let catalog = Catalog::bundled().unwrap();
    let w = fixed();
    let explicit = |text: &str| {
        catalog
            .command(text, &w.grants.0)
            .transpose()
            .unwrap()
            .map(|i| i.args["minutes"].as_u64().unwrap())
    };
    assert_eq!(explicit("Sentry 30m"), Some(30));
    for input in [
        "sentry 0m",
        "sentry 61m",
        "sentry 2m other",
        "quote: sentry 30m",
        "sentry 24h",
    ] {
        assert_eq!(explicit(input), None)
    }
}
