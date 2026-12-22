use super::*;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Matrix {
    host: BTreeSet<String>,
    removed: Vec<String>,
    renamed: BTreeMap<String, String>,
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
            org: if project == "*" { "*" } else { "acme" }.into(),
            project: if project == "*" { "*" } else { "api" }.into(),
            environment: if project == "*" { "*" } else { "prod" }.into(),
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
            &[],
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
        let edits = ["memory_write", "memory_append", "memory_edit"];
        assert!(edits.iter().all(|name| matrix.host.contains(*name)));
        // Connector investigations must not expose any shared-memory writes.
        assert!(actual.iter().all(|name| !edits.contains(&name.as_str())));
        // The synthetic connector scope has no verified dashboard administrator.
        let settings = ["slack_set_response_mode", "hoot_manage_connection"];
        assert!(settings.iter().all(|name| matrix.host.contains(*name)));
        assert!(actual.iter().all(|name| !settings.contains(&name.as_str())));
        let normal_host = matrix
            .host
            .iter()
            .filter(|name| !edits.contains(&name.as_str()) && !settings.contains(&name.as_str()));
        let mut expected = if tools {
            normal_host.clone().cloned().collect::<BTreeSet<String>>()
        } else {
            BTreeSet::new()
        };
        let host = Host::new(w.clone());
        let dynamic = Arc::new(catalog.offer(&w)).tools(&host);
        for name in normal_host {
            if !tools {
                assert!(!wire.contains(name), "disabled reference to {name}");
                continue;
            }
            let def = &request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["function"]["name"] == *name)
                .unwrap()["function"];
            let params = &def["parameters"];
            let example = &params["examples"][0];
            assert!(
                def["description"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!(" Example arguments: {example}")),
                "{name}"
            );
            assert!(
                schema::Object::compile(params).unwrap().check(example),
                "{name}"
            );
            assert!(offer.valid(name, &example.to_string()), "{name}");
            for bad in ["[]", "null", "{", r#"{"extra":true}"#] {
                assert!(!offer.valid(name, bad), "{name}");
            }
        }
        if !tools {
            assert!(wire.contains("No tools are available"));
            assert!(!wire.contains("Use at most six distinct tool calls"));
        }
        for provider in providers {
            let id = provider["id"].as_str().unwrap();
            let inventory = &matrix.providers[id];
            let declarations = provider["tools"].as_array().unwrap();
            assert_eq!(declarations.len(), inventory.len(), "{id}");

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

                assert!(
                    call(&dynamic, name, t["example"].clone()).await.is_ok(),
                    "{name}"
                );
                for bad in ["[]", "null", "{", r#"{"extra":true}"#] {
                    assert!(!offer.valid(name, bad), "{name}");
                }
                for (field, spec) in t["parameters"]["properties"].as_object().unwrap() {
                    let Some(limit) = spec["x-maxUtf8Bytes"].as_u64() else {
                        continue;
                    };
                    let mut args = t["example"].clone();
                    let exact = "é".repeat(limit as usize / 2);
                    for (value, valid) in [(&exact, true), (&format!("{exact}a"), false)] {
                        args[field] = json!(value);
                        assert_eq!(
                            offer.get(name).unwrap().schema.check(&args),
                            valid,
                            "{name}.{field}"
                        );
                        assert_eq!(
                            offer.valid(name, &args.to_string()),
                            valid,
                            "{name}.{field}"
                        );
                    }
                }
                // Registered for the run, advertised once its guide is loaded.
                let active = offer.active(name);
                assert_eq!(actual.iter().any(|n| n == name), active, "{name}");
                if active {
                    expected.insert(name.to_owned());
                }
                seen.insert(name.to_owned());
                let def = dynamic
                    .iter()
                    .find(|f| f.name().as_str() == name)
                    .unwrap()
                    .definition();
                assert_eq!(def.description, t["description"]);
                assert_eq!(def.parameters, t["parameters"]);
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
                        tools && dynamic.iter().any(|d| d.name().as_str() == name),
                        "{}: {name}",
                        skill["name"]
                    );
                }
            }
            let system = request["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap();
            assert!(!system.contains(provider["instructions"].as_str().unwrap()));
            for skill in references[id].as_array().unwrap() {
                let name = skill["name"].as_str().unwrap();
                let eligible = tools
                    && skill["tools"].as_array().unwrap().iter().all(|n| {
                        let tool = offer.get(n.as_str().unwrap());
                        tool.is_some_and(|t| t.grant(&w).is_some())
                    });
                assert_eq!(
                    system.matches(&format!("- {id}/{name}: ")).count(),
                    usize::from(eligible),
                    "{id}/{name}"
                );
                if eligible {
                    expected.insert("load_skill".to_owned());
                }
            }
        }
        assert_eq!(actual, expected.into_iter().collect::<Vec<_>>());
        seen.extend(actual.iter().cloned());
        for name in matrix.removed.iter().chain(matrix.renamed.keys()) {
            assert!(
                !wire
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|word| word == name),
                "unexpected alias {name}"
            );
        }
    }
    for inventory in matrix.providers.values() {
        assert!(inventory.keys().all(|name| seen.contains(name)));
    }
    assert_eq!(matrix.renamed.len(), 14);
    for name in matrix.renamed.values() {
        if matches!(
            name.as_str(),
            "hoot_manage_connection" | "slack_set_response_mode"
        ) {
            assert!(!seen.contains(name), "admin-only tool: {name}");
        } else {
            assert!(seen.contains(name), "{name}");
        }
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

#[test]
fn host_boundaries_match_the_published_units() {
    let offer = bundled().offer(&workspace());
    for (name, field, exact) in [
        ("slack_search_messages", "query", "é".repeat(50)),
        (
            "artifact_create_html",
            "html",
            format!("<p>{}a</p>", "é".repeat(8188)),
        ),
    ] {
        assert!(offer.valid(name, &json!({(field):exact}).to_string()));
        assert!(!offer.valid(name, &json!({(field):format!("{exact}a")}).to_string()));
    }
    assert!(!offer.valid(
        "hoot_manage_connection",
        r#"{"provider":"openrouter","operation":"disconnect"}"#
    ));
    assert!(!offer.valid("slack_set_response_mode", r#"{"mode":"history"}"#));
    assert!(!offer.valid("artifact_create_html", r#"{"html":"<script></script>"}"#));
}
