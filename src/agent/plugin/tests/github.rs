//! GitHub tools come from `plugins/github/tools.ts` in the bundled manifest.
//! These tests use that real manifest, not a fixture.
use super::*;

const CASES: &str = include_str!("../../../../plugins/github/tool-cases.json");
const NAMES: [&str; 34] = [
    "github_compare_commits",
    "github_get_commit",
    "github_get_issue",
    "github_get_pull_request",
    "github_get_release",
    "github_get_workflow_job",
    "github_get_workflow_run",
    "github_get_workflow_run_attempt",
    "github_list_check_annotations",
    "github_list_checks",
    "github_list_commit_pull_requests",
    "github_list_commit_statuses",
    "github_list_commits",
    "github_list_deployment_statuses",
    "github_list_deployments",
    "github_list_environments",
    "github_list_issue_comments",
    "github_list_issues",
    "github_list_labels",
    "github_list_milestones",
    "github_list_pull_request_files",
    "github_list_pull_request_reviews",
    "github_list_pull_requests",
    "github_list_releases",
    "github_list_repositories",
    "github_list_review_threads",
    "github_list_workflow_jobs",
    "github_list_workflow_runs",
    "github_list_workflows",
    "github_read_file",
    "github_resolve_tag",
    "github_search_code",
    "github_search_issues",
    "github_search_pull_requests",
];

fn connected() -> Workspace {
    granted(Workspace {
        github_owner: "acme".into(),
        ..workspace()
    })
}

/// GitHub is connected, but the channel has not approved it yet.
fn unapproved() -> Workspace {
    granted(Workspace {
        github_owner: "acme".into(),
        pending_sources: vec!["github".into()],
        ..workspace()
    })
}

fn github(offer: &Offer) -> BTreeSet<&str> {
    names(offer)
        .into_iter()
        .filter(|n| n.starts_with("github_"))
        .collect()
}

#[test]
fn the_manifest_replaces_the_built_in_github_definitions() {
    let catalog = bundled();
    assert!(catalog.migrated("github"));
    let offer = Arc::new(catalog.offer(&connected()));
    assert_eq!(github(&offer), BTreeSet::from(NAMES));

    let host = Host::new(connected());
    for def in offer.tools(&host).iter().map(|t| t.definition()) {
        if !def.name.as_str().starts_with("github_") {
            continue;
        }
        let name = def.name.as_str();
        assert_eq!(def.annotations.read_only_hint, Some(true), "{name}");
        assert_eq!(def.parameters["additionalProperties"], false, "{name}");
        let example = def.parameters["examples"][0].to_string();
        assert!(
            def.description
                .ends_with(&format!(" Example arguments: {example}")),
            "{name}"
        );
        // Every example passes the host's own checks for the same name.
        assert!(offer.valid(name, &example), "{name}");
    }
    let description = |name: &str| {
        offer
            .tools(&host)
            .into_iter()
            .find(|t| t.name().as_str() == name)
            .unwrap()
            .definition()
            .description
    };
    assert!(description("github_list_checks").contains("never the PR number"));
    assert!(description("github_list_pull_request_files").contains("No patches or contents"));

    let guidance = offer.guidance();
    assert_eq!(guidance.matches("- github/github: ").count(), 1);
    assert!(guidance.contains("Map a frame to source"));
    assert!(!guidance.contains("pass that SHA to github_list_checks"));
    // Only reviewed prose: never the owner or other workspace data.
    assert!(!guidance.contains("acme"));
}

#[test]
fn disconnected_or_unapproved_channels_get_no_github_tools_or_notes() {
    let catalog = bundled();
    let offer = catalog.offer(&workspace());
    assert!(github(&offer).is_empty());
    assert!(!offer.guidance().contains("github/"));

    let offer = catalog.offer(&unapproved().for_channel());
    assert!(github(&offer).is_empty());
    assert!(!offer.guidance().contains("github/"));
}

#[test]
fn shared_cases_match_the_declared_schema_and_the_host() {
    let offer = bundled().offer(&connected());
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let cases = cases["cases"].as_array().unwrap();
    for case in cases {
        let (name, args) = (case["tool"].as_str().unwrap(), case["args"].to_string());
        let valid = case["valid"].as_bool().unwrap();
        assert!(NAMES.contains(&name), "{name}");
        // The declared schema and binding together, as the run validates.
        assert_eq!(offer.valid(name, &args), valid, "{name} {args}");
        assert!(!valid_arguments(name, &args));
    }
    for name in NAMES {
        assert!(cases.iter().any(|c| c["tool"] == name), "{name}");
    }
}

/// "What changed in PR 42 and which checks failed?" as the model would
/// resolve it: discover, read the PR, list files, check its head SHA and read
/// one file at that SHA. Each call dispatches a generic invocation.
#[tokio::test]
async fn a_pull_request_investigation_dispatches_generic_invocations() {
    let offer = Arc::new(bundled().offer(&connected()));
    let host = Host::new(connected());
    let tools = offer.tools(&host);
    for (name, args) in [
        ("github_list_repositories", json!({})),
        (
            "github_get_pull_request",
            json!({"repo":"hoot","number":42}),
        ),
        (
            "github_list_pull_request_files",
            json!({"repo":"hoot","number":42}),
        ),
        (
            "github_list_checks",
            json!({"repo":"hoot","git_ref":"abcdef1"}),
        ),
        (
            "github_read_file",
            json!({"repo":"hoot","path":"src/lib.rs","start_line":121,"git_ref":"abcdef1"}),
        ),
        ("github_search_code", json!({"repo":"hoot","query":"retry"})),
        ("github_list_pull_requests", json!({"repo":"hoot"})),
        ("github_list_issues", json!({"repo":"hoot","state":"all"})),
        ("github_get_issue", json!({"repo":"hoot","number":17})),
    ] {
        call(&tools, name, args).await.unwrap();
    }
    assert!(host.failure.get().is_none());
    let calls = host.calls.lock().unwrap();
    let invocations: Vec<Invocation> = calls
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    for i in &invocations {
        assert_eq!(i.plugin, "github");
        assert_eq!(i.connection.as_deref(), Some("shared"));
        assert!(!i.writes);
        assert!(
            binding("github", &i.operation, &i.capabilities)
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        invocations
            .iter()
            .map(|i| i.operation.as_str())
            .collect::<Vec<_>>(),
        [
            "repositories",
            "pull",
            "files",
            "checks",
            "contents",
            "search",
            "pulls",
            "issues",
            "issue"
        ]
    );
}

#[tokio::test]
async fn invalid_github_calls_never_reach_the_host() {
    let offer = Arc::new(bundled().offer(&connected()));
    for (name, args) in [
        // A PR number is not a ref for checks.
        ("github_list_checks", json!({"repo":"hoot","number":42})),
        ("github_read_file", json!({"repo":"hoot","path":"../.env"})),
        (
            "github_read_file",
            json!({"repo":"hoot","path":"deploy/.env.production"}),
        ),
        (
            "github_search_code",
            json!({"repo":"acme/hoot","query":"x"}),
        ),
        ("github_list_repositories", json!({"page":11})),
        ("github_get_issue", json!({"repo":"hoot","number":"17"})),
    ] {
        assert!(!offer.valid(name, &args.to_string()), "{name} {args}");
        let host = Host::new(connected());
        assert!(call(&offer.tools(&host), name, args).await.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    // Former names are never advertised.
    for name in ["github_pull_request_files", "github_checks"] {
        assert!(!offer.valid(name, r#"{"repo":"hoot","number":42}"#));
        assert!(!names(&offer).contains(name));
    }
}

/// Instance A offered the tools. GitHub is then disconnected, or the channel
/// loses its approval, and instance B runs the call against current scope.
#[tokio::test]
async fn access_revoked_after_the_offer_is_terminal_on_any_instance() {
    let offer = Arc::new(bundled().offer(&connected()));
    let args = json!({"repo":"hoot","number":42});
    for live in [workspace(), unapproved().for_channel()] {
        let host = Host::new(live);
        let tools = offer.tools(&host);
        assert!(
            call(&tools, "github_get_pull_request", args.clone())
                .await
                .is_err()
        );
        assert_eq!(host.failure.get(), Some(&Failure::Revoked));
        assert!(
            call(&tools, "github_list_repositories", json!({}))
                .await
                .is_err()
        );
        assert!(host.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn the_model_receives_manifest_tools_and_github_notes_once() {
    let question = "What changed in PR 42 and which checks failed?";
    // Loading every GitHub guide earlier in the run activates each operation.
    let (requests, result) = exchange_in(
        &[
            "github/github",
            "github/investigate_ci",
            "github/investigate_issue",
            "github/review_pull_requests",
            "github/change_history",
            "github/investigate_deployment",
        ],
        connected(),
        question,
        bundled(),
        true,
        vec![text()],
    )
    .await;
    assert_eq!(result.unwrap().text, "Done.");
    let names = offered(&requests[0]);
    let unique: BTreeSet<_> = names.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), names.len(), "duplicate tool names");
    for name in NAMES {
        assert!(unique.contains(name), "{name}");
    }
    let manifest: Value = serde_json::from_str(BUNDLED).unwrap();
    let declared: Vec<_> = manifest["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "github")
        .unwrap()["tools"]
        .as_array()
        .unwrap()
        .clone();
    for tool in requests[0]["tools"].as_array().unwrap() {
        let f = &tool["function"];
        if let Some(d) = declared.iter().find(|d| d["name"] == f["name"]) {
            assert_eq!(f["description"], d["description"]);
            assert_eq!(f["parameters"], d["parameters"]);
        }
    }
    let system = requests[0]["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    let core = system.find("Only call tools in this request").unwrap();
    assert!(system.find("- github/github: ").unwrap() > core);
    assert_eq!(system.matches("- github/github: ").count(), 1);
    assert_eq!(system.matches("- github/investigate_ci: ").count(), 1);
    // The removed core-prompt duplicate stays out.
    assert!(!system.contains("Check the PR head SHA before attributing"));
    assert!(!system.contains("acme"));
}

#[tokio::test]
async fn a_github_batch_is_validated_before_any_dispatch() {
    let question = "Which checks failed on PR 42?";
    let invalid = batch(&[
        (
            "github_get_pull_request",
            json!({"repo":"hoot","number":42}),
        ),
        ("github_list_checks", json!({"repo":"hoot","number":42})),
    ]);
    let (requests, result) = exchange_in(
        &["github/github"],
        connected(),
        question,
        bundled(),
        true,
        vec![invalid, text()],
    )
    .await;
    assert_eq!(requests.len(), 2);
    assert!(result.is_ok());
    assert!(requests[1].to_string().contains("invalid_arguments"));

    let renamed = batch(&[("github_checks", json!({"repo":"hoot","git_ref":"main"}))]);
    let (_, result) = exchange_in(
        &["github/github"],
        connected(),
        question,
        bundled(),
        true,
        vec![renamed],
    )
    .await;
    assert_eq!(
        result.err(),
        Some(Failure::Stopped(crate::agent::Gap::Arguments))
    );

    // A valid call reaches the dispatcher, whose live scope check fails offline.
    let valid = batch(&[(
        "github_get_pull_request",
        json!({"repo":"hoot","number":42}),
    )]);
    let (requests, result) = exchange_in(
        &["github/github"],
        connected(),
        question,
        bundled(),
        true,
        vec![valid, text()],
    )
    .await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Revoked));

    // A disconnected channel is offered no GitHub tool to call.
    let call = batch(&[("github_list_repositories", json!({}))]);
    let (requests, result) =
        exchange_in(&[], workspace(), question, bundled(), true, vec![call]).await;
    assert!(
        !offered(&requests[0])
            .iter()
            .any(|n| n.starts_with("github_"))
    );
    assert_eq!(
        result.err(),
        Some(Failure::Stopped(crate::agent::Gap::Arguments))
    );
}

#[test]
fn unsupported_grants_and_absent_bundle_never_offer_source_access() {
    let mut w = connected();
    let grant = w
        .grants
        .0
        .iter_mut()
        .find(|g| g.plugin == "github")
        .unwrap();
    grant.resource = json!({"owner":"acme","path":"src"});
    assert!(github(&bundled().offer(&w)).is_empty());
    let mut w = connected();
    w.grants
        .0
        .iter_mut()
        .find(|g| g.plugin == "github")
        .unwrap()
        .connection = "personal".into();
    assert!(github(&bundled().offer(&w)).is_empty());
    let mut manifest: Value = serde_json::from_str(BUNDLED).unwrap();
    manifest["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] != "github");
    let offer = catalog(&manifest).offer(&connected());
    assert!(github(&offer).is_empty());
    assert!(!offer.guidance().contains("GitHub"));
}

/// The full bundled catalog before and after per-round selection. The
/// scripted transport reports fixed usage, so serialized bytes are the measure.
/// Measured with the Linear plugin still bundled: 74 tools and 86,355 schema
/// bytes (96,636 request bytes) before, 21 tools and 16,000 schema bytes
/// (26,396) after. Without it, 56 tools are offered before selection.
#[tokio::test]
async fn the_first_request_offers_a_bounded_selection_of_the_full_catalog() {
    let mut first = vec![];
    for catalog in [catalog(&serde_json::from_str(BUNDLED).unwrap()), bundled()] {
        let (requests, result) =
            exchange_in(&[], connected(), "Investigate", catalog, true, vec![text()]).await;
        result.unwrap();
        first.push(requests[0].clone());
    }
    let (before, after) = (offered(&first[0]), offered(&first[1]));
    let bytes = |r: &Value| (r["tools"].to_string().len(), r.to_string().len());
    let ((tools_before, all_before), (tools_after, all_after)) =
        (bytes(&first[0]), bytes(&first[1]));
    assert!(
        before.len() > after.len() && after.len() <= 24,
        "{} {}",
        before.len(),
        after.len()
    );
    assert!(
        tools_after * 4 < tools_before,
        "{tools_after} {tools_before}"
    );
    assert!(all_after * 3 < all_before, "{all_after} {all_before}");
    assert!(after.iter().all(|n| n == LOAD_SKILL || before.contains(n)));
    // Core controls and the guide catalog remain; GitHub waits for its guide.
    for name in [
        LOAD_SKILL,
        "slack_read_thread",
        "memory_read",
        "hoot_list_connections",
    ] {
        assert!(after.iter().any(|n| n == name), "{name}");
    }
    assert!(NAMES.iter().all(|n| !after.iter().any(|a| a == n)));
    let system = first[1]["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(system.contains("- github/github: "));
}
