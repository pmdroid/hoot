//! Parity tests for the Linear tools declared in `plugins/linear/tools.ts`.
//! They load the manifest built into this binary, so they check the exact
//! definitions and guidance Rig sends to the model.
use super::*;

const CASES: &str = include_str!("../../../../plugins/linear/tool-cases.json");

/// Advertised name, planner operation and whether the call is a confirmed proposal.
const TOOLS: [(&str, &str, bool); 10] = [
    ("linear_get_issue", "issue", false),
    ("linear_list_projects", "Projects", false),
    ("linear_list_teams", "Teams", false),
    ("linear_get_project", "GetProject", false),
    ("linear_list_open_issues", "OpenIssues", false),
    ("linear_search_issue_titles", "Search", false),
    ("linear_create_issue", "Create", true),
    ("linear_add_comment", "Comment", true),
    ("linear_update_status", "Status", true),
    ("linear_follow_issue", "Follow", true),
];
const WRITER: [&str; 3] = [
    "linear_create_issue",
    "linear_add_comment",
    "linear_update_status",
];

fn bundled() -> Arc<Catalog> {
    Arc::new(Catalog::bundled().unwrap())
}

fn linear(offer: &Offer) -> BTreeSet<&str> {
    names(offer)
        .into_iter()
        .filter(|n| n.starts_with("linear_"))
        .collect()
}

pub(super) fn declared() -> Vec<Value> {
    let m: Value = serde_json::from_str(BUNDLED).unwrap();
    let p = m["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "linear")
        .unwrap();
    p["tools"].as_array().unwrap().clone()
}

#[test]
fn the_bundled_manifest_declares_every_linear_tool_on_its_planner_operation() {
    let catalog = bundled();
    assert!(catalog.migrated("linear"));
    let tools = declared();
    assert_eq!(tools.len(), TOOLS.len());
    for (name, operation, writes) in TOOLS {
        let t = tools.iter().find(|t| t["name"] == name).expect(name);
        assert_eq!(t["operation"], operation, "{name}");
        assert_eq!(t["access"] == "write", writes, "{name}");
        let caps = t["capabilities"].as_array().unwrap();
        assert_eq!(
            caps.contains(&json!("writer")),
            WRITER.contains(&name),
            "{name} writer access"
        );
        // The model sees the JSON example in the description, and it passes the host check.
        let example = t["example"].to_string();
        let description = t["description"].as_str().unwrap();
        assert!(description.ends_with(&format!(" Example arguments: {example}")));
        assert!(valid_arguments(name, &example), "{name} {example}");
        assert_eq!(t["parameters"]["additionalProperties"], false, "{name}");
    }
    // `access` and intermediate GraphQL steps stay internal.
    assert!(!tools.iter().any(|t| t["operation"] == "access"));
}

#[test]
fn shared_cases_match_the_sdk_schema_and_the_host_checks() {
    let offer = bundled().offer(&workspace());
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let cases = cases["cases"].as_array().unwrap();
    for (name, ..) in TOOLS {
        assert!(
            cases
                .iter()
                .any(|c| c["tool"] == name && c["valid"] == true)
        );
        assert!(
            cases
                .iter()
                .any(|c| c["tool"] == name && c["valid"] == false)
        );
    }
    for case in cases {
        let (name, args) = (case["tool"].as_str().unwrap(), case["args"].to_string());
        let valid = case["valid"].as_bool().unwrap();
        assert_eq!(offer.valid(name, &args), valid, "manifest {name} {args}");
        assert_eq!(valid_arguments(name, &args), valid, "host {name} {args}");
    }
}

#[tokio::test]
async fn valid_calls_reach_the_existing_host_handlers() {
    let offer = Arc::new(bundled().offer(&workspace()));
    let host = Host::new(workspace());
    let tools = offer.tools(&host);
    for (name, _, writes) in TOOLS {
        let def = tools
            .iter()
            .find(|t| t.name().as_str() == name)
            .unwrap()
            .definition();
        // Writes and follows keep the host's preview and thread-bound confirmation.
        assert_eq!(def.annotations.read_only_hint, Some(!writes), "{name}");
        let example =
            declared().into_iter().find(|t| t["name"] == name).unwrap()["example"].clone();
        call(&tools, name, example).await.unwrap();
    }
    let calls = host.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), TOOLS.len());
    for (call, (tool, op, writes)) in calls.iter().zip(TOOLS) {
        let i: Invocation = serde_json::from_str(call).unwrap();
        assert_eq!(
            (i.tool.as_str(), i.operation.as_str(), i.writes),
            (tool, op, writes)
        );
    }
    assert!(host.failure.get().is_none());
}

#[tokio::test]
async fn invalid_calls_never_reach_the_host() {
    let offer = Arc::new(bundled().offer(&workspace()));
    for (name, args) in [
        ("linear_get_issue", json!({"identifier":"eng-42"})),
        ("linear_list_open_issues", json!({"project":"Checkout"})),
        (
            "linear_search_issue_titles",
            json!({"query":"x","team":"ENG"}),
        ),
        (
            "linear_create_issue",
            json!({"team":"Engineering","title":"x"}),
        ),
        (
            "linear_add_comment",
            json!({"identifier":"ENG-42","body":"   "}),
        ),
        ("linear_update_status", json!({"identifier":"ENG-42"})),
        (
            "linear_follow_issue",
            json!({"identifier":"ENG-42","hours":48}),
        ),
    ] {
        let host = Host::new(workspace());
        assert!(
            call(&offer.tools(&host), name, args).await.is_err(),
            "{name}"
        );
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
}

#[tokio::test]
async fn disconnected_unapproved_and_read_only_channels_get_only_their_tools() {
    let catalog = bundled();
    let all: BTreeSet<&str> = TOOLS.iter().map(|t| t.0).collect();
    let offer = catalog.offer(&workspace());
    assert_eq!(linear(&offer), all);
    let guidance = offer.guidance();
    assert_eq!(guidance.matches("- linear/linear: ").count(), 1);
    assert!(guidance.contains("linear/draft_change"));

    // The local follow proposal remains available without provider writes.
    let mut read_only = workspace();
    read_only.linear_writes = false;
    let live = granted(read_only);
    let offer = Arc::new(catalog.offer(&live));
    let expected: BTreeSet<&str> = all
        .iter()
        .copied()
        .filter(|n| !WRITER.contains(n))
        .collect();
    assert_eq!(linear(&offer), expected);
    assert!(offer.guidance().contains("linear/follow"));
    assert!(offer.get("linear_follow_issue").is_some());
    assert!(offer.get("linear_create_issue").is_none());
    assert_eq!(offer.guidance().matches("- linear/linear: ").count(), 1);
    assert!(!offer.guidance().contains("linear/draft_change"));
    assert!(!offer.guidance().contains("a team key alone is enough"));

    // Disconnected, or connected but not yet approved for this channel.
    let mut disconnected = workspace();
    disconnected.linear_scope.clear();
    let mut pending = workspace();
    pending.pending_sources = vec!["linear".into()];
    for w in [granted(disconnected), granted(pending)] {
        let offer = catalog.offer(&w);
        assert!(linear(&offer).is_empty());
        assert!(!offer.guidance().contains("linear/"));
    }

    // Writer access revoked after the offer: the confirmed draft is terminal.
    let offer = Arc::new(catalog.offer(&workspace()));
    let mut revoked = workspace();
    revoked.linear_writes = false;
    let host = Host::new(granted(revoked));
    let draft = json!({"identifier":"ENG-42","body":"Ready for review"});
    assert!(
        call(&offer.tools(&host), "linear_add_comment", draft)
            .await
            .is_err()
    );
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
    assert!(host.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_linear_guide_is_returned_only_on_request() {
    let offer = Arc::new(bundled().offer(&workspace()));
    let guide = include_str!("../../../../plugins/linear/SKILL.md");
    assert!(!offer.guidance().contains(guide));
    let host = Host::new(workspace());
    let result = call(
        &offer.tools(&host),
        "load_skill",
        json!({"id":"linear/linear"}),
    )
    .await
    .unwrap();
    assert_eq!(result.as_text(), Some(guide));
}

#[tokio::test]
async fn the_paws_workflow_guide_is_available_from_linear_without_direct_paws_tools() {
    let offer = Arc::new(bundled().offer(&workspace()));
    assert!(offer.guidance().contains("linear/delegate_to_paws"));
    let host = Host::new(workspace());
    let tools = offer.tools(&host);
    let result = call(
        &tools,
        "load_skill",
        json!({"id":"linear/delegate_to_paws"}),
    )
    .await
    .unwrap();
    let guide = include_str!("../../../../plugins/linear/skills/delegate-to-paws.md");
    assert_eq!(result.as_text(), Some(guide));
    assert!(guide.contains("independent_review"));
    assert!(guide.contains("do not file or delegate"));
    assert!(guide.contains("delegate_to_paws: true"));
    assert_eq!(
        guide,
        include_str!("../../../../extensions/paws/SKILL.md"),
        "the extension source documents the same workflow Linear offers"
    );
    let names = names(&offer);
    assert!(names.contains("linear_create_issue"));
    assert!(!names.contains("paws_start_work"));
    assert!(!names.contains("paws_issue_status"));
}

#[tokio::test]
async fn the_model_request_carries_the_sdk_tools_and_one_copy_of_the_guidance() {
    let (requests, result) = exchange(
        &["linear/linear", "linear/draft_change", "linear/follow"],
        bundled(),
        true,
        vec![text()],
    )
    .await;
    assert_eq!(result.unwrap().text, "Done.");
    let offered = offered(&requests[0]);
    for (name, ..) in TOOLS {
        assert_eq!(offered.iter().filter(|n| *n == name).count(), 1, "{name}");
    }
    let tools = requests[0]["tools"].as_array().unwrap();
    for t in declared() {
        let sent = tools
            .iter()
            .find(|s| s["function"]["name"] == t["name"])
            .unwrap();
        assert_eq!(sent["function"]["description"], t["description"]);
        assert_eq!(sent["function"]["parameters"], t["parameters"]);
    }
    let system = requests[0]["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(system.matches("- linear/linear: ").count(), 1);
    // The old hardcoded paragraph is gone from the core prompt.
    assert!(!system.contains("Use linear_list_open_issues for open work"));
}

#[tokio::test]
async fn natural_language_workflows_dispatch_through_the_live_scope_check() {
    // "What's still open for PAS?" resolves the team, then lists open work.
    // Offline, the live scope check fails as revoked, so nothing reaches Linear.
    for (name, args) in [
        ("linear_list_teams", json!({"query":"PAS"})),
        ("linear_list_open_issues", json!({"team":"PAS"})),
        ("linear_get_issue", json!({"identifier":"ENG-42"})),
        (
            "linear_add_comment",
            json!({"identifier":"ENG-42","body":"Ready for review"}),
        ),
    ] {
        let (requests, result) = exchange(
            &["linear/linear", "linear/draft_change", "linear/follow"],
            bundled(),
            true,
            vec![batch(&[(name, args)]), text()],
        )
        .await;
        assert_eq!(requests.len(), 1, "{name}");
        assert_eq!(result.err(), Some(Failure::Revoked), "{name}");
    }
    let invalid = batch(&[("linear_list_open_issues", json!({"project":"Checkout"}))]);
    let (requests, result) = exchange(
        &["linear/linear", "linear/draft_change", "linear/follow"],
        bundled(),
        true,
        vec![invalid, text()],
    )
    .await;
    assert!(result.is_ok());
    assert!(requests[1].to_string().contains("invalid_arguments"));
    // Retired names are never eligible for correction.
    for (name, args) in [
        ("linear_issue", json!({"identifier":"ENG-42"})),
        ("linear_search_issues", json!({"query":"timeout"})),
        ("linear_comment", json!({"identifier":"ENG-42","body":"x"})),
    ] {
        let (requests, result) = exchange(
            &["linear/linear", "linear/draft_change", "linear/follow"],
            bundled(),
            true,
            vec![batch(&[(name, args)])],
        )
        .await;
        assert_eq!(requests.len(), 1, "{name}");
        assert_eq!(
            result.err(),
            Some(Failure::Stopped(crate::agent::Gap::Arguments)),
            "{name}"
        );
    }
}

#[tokio::test]
async fn workflows_reject_unreviewed_scopes_and_keep_saved_proposals() {
    let catalog = bundled();
    for resource in [
        json!({}),
        json!({"scope":"project"}),
        json!({"scope":"workspace","project":"other"}),
    ] {
        let mut w = workspace();
        for grant in &mut w.grants.0 {
            if grant.plugin == "linear" {
                grant.resource = resource.clone();
            }
        }
        assert!(linear(&catalog.offer(&w)).is_empty());
    }
    for (name, old) in [
        (
            "linear_add_comment",
            json!({"Comment":{"identifier":"ENG-42","body":"Please review"}}),
        ),
        (
            "linear_update_status",
            json!({"Status":{"identifier":"ENG-42","status":"Done"}}),
        ),
        (
            "linear_follow_issue",
            json!({"Follow":{"identifier":"ENG-42"}}),
        ),
        (
            "linear_create_issue",
            json!({"Create":{"team":"ENG","project":null,"description":null,"title":"Fix"}}),
        ),
    ] {
        let decoded = catalog.decode("replay", json!({"action":old})).await;
        let action = decoded.unwrap().unwrap();
        catalog.verify(&action, &workspace()).unwrap();
        let mut args = old.as_object().unwrap().values().next().unwrap().clone();
        args.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        let offer = catalog.offer(&workspace());
        let Some(Call::Plugin(mut new)) = offer.get(name).unwrap().accept(&args.to_string()) else {
            panic!("missing workflow")
        };
        new.connection = Some(broker::SHARED.into());
        assert_eq!(new, action);
    }
}
