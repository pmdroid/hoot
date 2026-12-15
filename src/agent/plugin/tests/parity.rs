use super::*;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Matrix {
    host: BTreeSet<String>,
    removed: Vec<String>,
    proposed17: BTreeMap<String, String>,
    providers: BTreeMap<String, BTreeMap<String, String>>,
}

fn matrix() -> Matrix {
    serde_json::from_str(include_str!(
        "../../../../packages/sdk/fixtures/tool-parity.json"
    ))
    .unwrap()
}

#[tokio::test]
async fn bundled_requests_match_the_reviewed_inventory_and_live_grants() {
    let matrix = matrix();
    let catalog = bundled();
    let manifest: Value = serde_json::from_str(BUNDLED).unwrap();
    let references: Value = serde_json::from_str(include_str!(
        "../../../../packages/sdk/fixtures/skill-references.json"
    ))
    .unwrap();
    let providers = manifest["providers"].as_array().unwrap();
    assert_eq!(providers.len(), matrix.providers.len());
    let mut seen = BTreeSet::new();
    for (project, writer, blocked, tools) in [
        ("42", true, false, true),
        (crate::Source::ALL, true, false, true),
        ("42", false, false, true),
        ("42", true, true, true),
        ("42", true, false, false),
    ] {
        let mut w = granted(Workspace {
            github_owner: "acme".into(),
            project_id: project.into(),
            linear_writes: writer,
            ..workspace()
        });
        if blocked {
            for grant in &mut w.grants.0 {
                grant.approved = false;
            }
        }
        let offer = catalog.offer(&w);
        let (requests, result) = exchange_in(
            w.clone(),
            "Investigate",
            catalog.clone(),
            tools,
            vec![text()],
        )
        .await;
        result.unwrap();
        let request = &requests[0];
        let wire = request.to_string();
        let mut actual = offered(request);
        actual.sort();
        let mut expected = if tools {
            matrix.host.clone()
        } else {
            BTreeSet::new()
        };
        for provider in providers {
            let id = provider["id"].as_str().unwrap();
            let inventory = &matrix.providers[id];
            let declarations = provider["tools"].as_array().unwrap();
            assert_eq!(declarations.len(), inventory.len(), "{id}");
            let mut active = false;
            for t in declarations {
                let name = t["name"].as_str().unwrap();
                assert_eq!(t["operation"], inventory[name], "{name}");
                let eligible = t["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|c| w.capable(id, c.as_str().unwrap()));
                assert_eq!(
                    offer.valid(name, &t["example"].to_string()),
                    eligible,
                    "{name}"
                );
                if !tools || !eligible {
                    assert!(!wire.contains(name), "disabled reference to {name}");
                    continue;
                }
                active = true;
                assert!(expected.insert(name.to_owned()), "{name}");
                let def = request["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|f| f["function"]["name"] == name)
                    .unwrap_or_else(|| panic!("missing {name}"));
                for key in ["description", "parameters"] {
                    assert_eq!(def["function"][key], t[key], "{name} {key}");
                }
                for field in t["parameters"]["properties"].as_object().unwrap().values() {
                    assert!(
                        field["description"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty()),
                        "{name}"
                    );
                }
            }
            // A skill may name a subset of this plugin's tools. A reference
            // cannot make a missing read or writer grant valid.
            for skill in references[id].as_array().unwrap() {
                for name in skill["tools"].as_array().unwrap() {
                    let t = declarations.iter().find(|t| t["name"] == *name).unwrap();
                    let name = name.as_str().unwrap();
                    assert_eq!(
                        tools && offer.valid(name, &t["example"].to_string()),
                        actual.iter().any(|n| n == name),
                        "{}: {name}",
                        skill["name"]
                    );
                }
            }
            let system = request["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap();
            assert_eq!(
                system
                    .matches(provider["instructions"].as_str().unwrap())
                    .count(),
                usize::from(active),
                "{id}"
            );
        }
        assert_eq!(actual, expected.into_iter().collect::<Vec<_>>());
        seen.extend(actual);
        for name in matrix.removed.iter().chain(matrix.proposed17.values()) {
            assert!(!wire.contains(name), "unexpected alias {name}");
        }
    }
    for inventory in matrix.providers.values() {
        assert!(inventory.keys().all(|name| seen.contains(name)));
    }
    assert_eq!(matrix.proposed17.len(), 18);
    for name in matrix.proposed17.keys() {
        assert_eq!(
            seen.contains(name),
            !matrix.removed.contains(name),
            "{name}"
        );
    }
}

#[test]
fn missing_declarations_cannot_fall_back_to_host_parsers() {
    let empty = catalog(&json!({"version":2,"providers":[]}));
    let offer = empty.offer(&workspace());
    let manifest: Value = serde_json::from_str(BUNDLED).unwrap();
    for p in manifest["providers"].as_array().unwrap() {
        for t in p["tools"].as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            assert!(!offer.valid(name, &t["example"].to_string()), "{name}");
        }
    }
    assert!(bundled().probe().guidance().is_empty());
}
