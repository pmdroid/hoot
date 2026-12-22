//! Offline tests against the SDK sample entry (packages/sdk/fixtures/setup)
//! and its QuickJS planner. Two `Host`s with separately loaded registries
//! share one store, as two replicas share PostgreSQL.
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::{
    host::{Error, Host, OptionsRequest, Reads, SaveRequest, TestRequest},
    manifest::Registry,
    store::{Who, memory::Memory},
    values::Fields,
    *,
};

const KEY: &str = "sk-sample-key-1";
const ROTATED: &str = "sk-sample-key-2";

/// The sample service: an account check, organizations and paged repositories.
/// (operation, read options, API key) of each read.
type Call = (String, Map<String, Value>, Option<String>);

#[derive(Default)]
struct Service {
    keys: Mutex<Vec<String>>,
    calls: Mutex<Vec<Call>>,
}

impl Service {
    fn with_keys(keys: &[&str]) -> Arc<Self> {
        let s = Self::default();
        *s.keys.lock().unwrap() = keys.iter().map(|k| (*k).to_owned()).collect();
        Arc::new(s)
    }
}

#[async_trait::async_trait]
impl Reads for Service {
    async fn read(
        &self,
        plugin: &str,
        operation: &str,
        options: &Map<String, Value>,
        credentials: Option<&Fields>,
    ) -> anyhow::Result<Value> {
        assert_eq!(plugin, "sample_agent");
        let key = credentials
            .and_then(|f| f.get("api_key"))
            .map(|k| String::from_utf8(k.to_vec()).unwrap());
        self.calls
            .lock()
            .unwrap()
            .push((operation.into(), options.clone(), key.clone()));
        anyhow::ensure!(
            key.as_ref()
                .is_some_and(|k| self.keys.lock().unwrap().contains(k)),
            "provider said: invalid key {key:?}"
        );
        Ok(match operation {
            "account" => json!({"login": "octo"}),
            "organizations" => json!({"items": [
                {"id": "acme", "name": "Acme Inc"},
                {"id": "Not Valid", "name": "Rejected by value_pattern"},
            ]}),
            "repositories" => {
                let org = options["organization"].as_str().unwrap();
                let all = [
                    ("api", "Public API"),
                    ("api-docs", ""),
                    ("api-gateway", "Edge proxy"),
                    ("web", "Site"),
                ];
                let query = options.get("query").and_then(Value::as_str).unwrap_or("");
                let rows: Vec<Value> = all
                    .iter()
                    .map(|(n, d)| json!({"full_name": format!("{org}/{n}"), "description": d}))
                    .filter(|r| r["full_name"].as_str().unwrap().contains(query))
                    .collect();
                // Two items per page; the cursor is the next offset.
                let start: usize = options
                    .get("cursor")
                    .and_then(Value::as_str)
                    .map_or(0, |c| c.parse().unwrap());
                let page: Vec<_> = rows.iter().skip(start).take(2).cloned().collect();
                let mut out = json!({"items": page});
                if start + 2 < rows.len() {
                    out["cursor"] = json!((start + 2).to_string());
                }
                out
            }
            _ => anyhow::bail!("unknown"),
        })
    }
}

struct Replica {
    setup: Setup,
}

impl Replica {
    fn new(reads: Arc<dyn Reads>) -> Self {
        Self {
            setup: Setup::fixtures(reads),
        }
    }

    fn host<'a>(&'a self, store: &'a Memory) -> Host<'a> {
        Host {
            registry: &self.setup.registry,
            store,
            reads: self.setup.reads.as_deref().unwrap(),
        }
    }
}

fn admin(session: &str) -> Who<'_> {
    Who {
        session_id: session,
        actor: "U1",
        session: None,
    }
}

fn revision(registry: &Registry) -> String {
    registry.entry("sample_agent").unwrap().revision.clone()
}

fn save_req(value: Value) -> SaveRequest {
    serde_json::from_value(value).unwrap()
}

fn base_values() -> Value {
    json!({
        "organization": "acme",
        "repository": "acme/api",
        "branch": "release/1",
        "model": "fast",
        "autoCreatePR": false,
        "prTitlePrefix": "[hoot]",
        "maxMinutes": 45,
        "channel": "C1",
    })
}

#[test]
fn loads_reviewed_manifests_and_fails_closed() {
    let bundled = Registry::bundled().unwrap();
    // Bundled planners are registered even before any plugin declares setup.
    assert!(bundled.planner("linear").is_some());
    let fixtures = include_str!(concat!(env!("OUT_DIR"), "/setup-fixtures.json"));
    let registry = Registry::load(fixtures, &[]).unwrap();
    assert_eq!(registry.entries().len(), 2);
    // Without a planner an entry is listed but inactive.
    assert!(registry.planner("sample_agent").is_none());
    // The checked-in SDK fixture is the same manifest the build produces.
    let checked_in: Value = serde_json::from_str(include_str!(
        "../../../packages/sdk/fixtures/setup/manifest.json"
    ))
    .unwrap();
    assert_eq!(checked_in, serde_json::from_str::<Value>(fixtures).unwrap());

    let base: Value = serde_json::from_str(fixtures).unwrap();
    let mutate = |f: &dyn Fn(&mut Value)| {
        let mut m = base.clone();
        f(&mut m);
        Registry::load(&m.to_string(), &[]).is_err()
    };
    assert!(mutate(&|m| m["version"] = json!(2)));
    assert!(mutate(&|m| m["extra"] = json!(true)));
    // Any edit without a matching revision is refused.
    assert!(mutate(&|m| m["plugins"][1]["summary"] = json!("Changed")));
    let resign = |m: &mut Value| {
        let r = manifest::revision(&m["plugins"][1]).unwrap();
        m["plugins"][1]["revision"] = json!(r);
    };
    let icon = json!({"path":"M12 1L23 12L12 23L1 12Z","color":"#8056E5"});
    assert!(!mutate(&|m| {
        m["plugins"][1]["icon"] = icon.clone();
        resign(m);
    }));
    for invalid in [
        Value::Null,
        json!({"path":"<svg/>","color":"#8056E5"}),
        json!({"path":"M1 2","color":"url(https://example.org)"}),
        json!({"path":"M1 2","color":"#abcdef","href":"example"}),
    ] {
        assert!(mutate(&|m| {
            m["plugins"][1]["icon"] = invalid.clone();
            resign(m);
        }));
    }
    let cases: [&dyn Fn(&mut Value); 6] = [
        &|m| m["plugins"][1]["sections"][0]["fields"][0]["kind"] = json!("color"),
        &|m| m["plugins"][1]["sections"][0]["fields"][0]["unknown"] = json!(1),
        &|m| m["plugins"][1]["auth"][0]["kind"] = json!("saml"),
        &|m| m["plugins"][1]["actions"][0]["id"] = json!("launch"),
        &|m| m["plugins"][1]["sections"][2]["fields"][0]["source"] = json!("slack_users"),
        &|m| {
            m["plugins"][1]["sections"][1]["fields"][2]["visible_when"] =
                json!({"field": "nope", "equals": true})
        },
    ];
    for case in cases {
        assert!(mutate(&|m| {
            case(m);
            resign(m);
        }));
    }
    // A re-signed but otherwise valid edit loads, so the checks above are real.
    assert!(!mutate(&|m| {
        m["plugins"][1]["summary"] = json!("Changed");
        resign(m);
    }));
}

#[tokio::test]
async fn replays_the_sdk_option_exchanges() {
    let exchanges: Value = serde_json::from_str(include_str!(
        "../../../packages/sdk/fixtures/setup/options.json"
    ))
    .unwrap();
    let registry = Setup::fixtures(Arc::new(Unavailable)).registry;
    let entry = registry.entry("sample_agent").unwrap();
    let planner = registry.planner("sample_agent").unwrap();
    for ex in exchanges["exchanges"].as_array().unwrap() {
        let source = entry.source(ex["source"].as_str().unwrap()).unwrap();
        // The planner turns the exchange args into these read options.
        let input = json!({"operation": source.operation, "args": ex["args"], "results": []});
        let step = planner.run(input.clone()).await.unwrap();
        assert_eq!(step["read"]["options"], ex["args"], "{}", ex["about"]);
        let mut input = input;
        input["results"] = json!([ex["result"]]);
        let done = planner.run(input).await.unwrap();
        let data = done["done"]["data"].as_object().unwrap().clone();
        let (options, cursor) = host::options(source, data).await.unwrap();
        assert_eq!(Value::Array(options), ex["options"], "{}", ex["about"]);
        assert_eq!(cursor.as_deref(), ex["result"]["cursor"].as_str());
    }
}

#[tokio::test]
async fn two_replicas_share_settings_candidates_and_revisions() {
    let service = Service::with_keys(&[KEY]);
    let a = Replica::new(service.clone());
    let b = Replica::new(service.clone());
    let store = Memory::with_channels(&[("C1", "incidents")]);
    let (ha, hb) = (a.host(&store), b.host(&store));
    let schema = revision(&a.setup.registry);
    assert_eq!(schema, revision(&b.setup.registry));
    let who = admin("session-1");

    // Nothing is stored yet; private fields report only presence.
    let view = ha.describe("shared").await.unwrap();
    let sample = &view["plugins"][1];
    assert_eq!(sample["active"], true);
    assert_eq!(sample["settings"]["revision"], 0);
    assert_eq!(
        sample["settings"]["stored"],
        json!({"webhookSecret": false})
    );
    assert_eq!(
        view["plugins"][0]["active"], false,
        "the github fixture has no planner"
    );

    // A bad unsaved key fails without echoing the provider's text.
    let test = |key: &str| -> TestRequest {
        serde_json::from_value(json!({"schema_revision": schema, "auth": "sample_agent_key", "fields": {"api_key": key}}))
            .unwrap()
    };
    assert_eq!(
        ha.test(&who, "sample_agent", "shared", test("sk-wrong"))
            .await,
        Err(Error::Unavailable)
    );
    // A passing test on replica A yields a candidate replica B accepts.
    let passed = ha
        .test(&who, "sample_agent", "shared", test(KEY))
        .await
        .unwrap();
    let candidate = passed["candidate"].as_str().unwrap().to_owned();
    assert!(!passed.to_string().contains(KEY));

    let opts = |field: &str, inputs: Value, extra: Value| -> OptionsRequest {
        let mut v = json!({"schema_revision": schema, "field": field, "inputs": inputs, "candidate": candidate});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    };
    let orgs = hb
        .options(
            &who,
            "sample_agent",
            "shared",
            opts("organization", json!({}), json!({})),
        )
        .await
        .unwrap();
    assert_eq!(
        orgs["options"],
        json!([{"value": "acme", "label": "Acme Inc"}])
    );
    // Dependent dropdowns need their inputs, and only those.
    assert!(matches!(
        hb.options(
            &who,
            "sample_agent",
            "shared",
            opts("repository", json!({}), json!({}))
        )
        .await,
        Err(Error::Bad(_))
    ));
    assert!(matches!(
        hb.options(
            &who,
            "sample_agent",
            "shared",
            opts(
                "repository",
                json!({"organization": "acme", "branch": "x"}),
                json!({})
            )
        )
        .await,
        Err(Error::Bad(_))
    ));
    let first = hb
        .options(
            &who,
            "sample_agent",
            "shared",
            opts(
                "repository",
                json!({"organization": "acme"}),
                json!({"query": "api"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        first,
        json!({"options": [
            {"value": "acme/api", "label": "acme/api", "detail": "Public API"},
            {"value": "acme/api-docs", "label": "acme/api-docs"},
        ], "cursor": "2"})
    );
    let next = ha
        .options(
            &who,
            "sample_agent",
            "shared",
            opts(
                "repository",
                json!({"organization": "acme"}),
                json!({"query": "api", "cursor": "2"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(next["options"][0]["value"], "acme/api-gateway");
    assert_eq!(next["cursor"], Value::Null);
    // Host channel picker needs no read.
    let channels = ha
        .options(
            &who,
            "sample_agent",
            "shared",
            opts("channel", json!({}), json!({})),
        )
        .await
        .unwrap();
    assert_eq!(
        channels["options"],
        json!([{"value": "C1", "label": "#incidents"}])
    );
    // Another session cannot use the candidate.
    assert_eq!(
        hb.options(
            &admin("session-2"),
            "sample_agent",
            "shared",
            opts("organization", json!({}), json!({}))
        )
        .await,
        Err(Error::Stale)
    );
    // The planner never sees credentials: only the reader does.
    for (_, options, _) in service.calls.lock().unwrap().iter() {
        assert!(!Value::Object(options.clone()).to_string().contains("sk-"));
    }

    // Concurrent first saves from both replicas: exactly one wins. Both
    // store the same secret so later checks hold whichever replica wins.
    let save = |rev: i64, extra: Value| {
        let mut v = json!({"revision": rev, "schema_revision": schema, "auth": "sample_agent_key", "values": base_values()});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        save_req(v)
    };
    let (ra, rb) = tokio::join!(
        ha.save(&who, "sample_agent", "shared", save(0, json!({"candidate": candidate, "private": {"webhookSecret": {"action": "replace", "value": "whsec-1"}}}))),
        hb.save(&who, "sample_agent", "shared", save(0, json!({"credentials": {"action": "replace", "fields": {"api_key": KEY}}, "private": {"webhookSecret": {"action": "replace", "value": "whsec-1"}}}))),
    );
    assert!(ra.is_ok() ^ rb.is_ok(), "{ra:?} {rb:?}");
    assert_eq!(ra.as_ref().err().or(rb.as_ref().err()), Some(&Error::Stale));
    let saved = hb.describe_plugin("sample_agent", "shared").await.unwrap();
    let settings = &saved["settings"];
    assert_eq!(settings["revision"], 1);
    assert_eq!(settings["schema_revision"], json!(schema));
    assert_eq!(settings["credentials"], json!({"sample_agent_key": true}));
    // Hidden fields are not stored; defaults fill omitted values.
    assert_eq!(settings["values"]["prTitlePrefix"], Value::Null);
    assert_eq!(settings["values"]["maxMinutes"], 45);
    assert!(!saved.to_string().contains(KEY) && !saved.to_string().contains("whsec"));
    assert_eq!(
        store.vault("sample_agent_key", "shared").unwrap()["api_key"].as_slice(),
        KEY.as_bytes()
    );

    // A stale revision, stale schema or reused candidate is refused.
    assert_eq!(
        ha.save(&who, "sample_agent", "shared", save(0, json!({})))
            .await,
        Err(Error::Stale)
    );
    let mut old_schema = save(1, json!({}));
    old_schema.schema_revision = "0".repeat(64);
    assert_eq!(
        ha.save(&who, "sample_agent", "shared", old_schema).await,
        Err(Error::Stale)
    );
    if ra.is_ok() {
        assert_eq!(
            hb.save(
                &who,
                "sample_agent",
                "shared",
                save(1, json!({"candidate": candidate}))
            )
            .await,
            Err(Error::Stale)
        );
    }

    // Rejected options: a repository the service does not offer, a channel
    // that is not approved, a choice outside the list and an unknown field.
    for (field, value) in [
        ("repository", json!("acme/secret-repo")),
        ("channel", json!("C9")),
        ("model", json!("turbo")),
        ("maxMinutes", json!(4)),
        ("branch", json!("bad branch")),
        ("unknown", json!("x")),
    ] {
        let mut values = base_values();
        values[field] = value;
        let res = hb
            .save(
                &who,
                "sample_agent",
                "shared",
                save(1, json!({"values": values})),
            )
            .await;
        assert!(matches!(res, Err(Error::Bad(_))), "{field}: {res:?}");
    }
    // Secrets cannot be set through plain values.
    let mut values = base_values();
    values["webhookSecret"] = json!("plain");
    assert!(matches!(
        hb.save(
            &who,
            "sample_agent",
            "shared",
            save(1, json!({"values": values}))
        )
        .await,
        Err(Error::Bad(_))
    ));

    // Rotation on replica B takes effect for reads on replica A at once.
    service.keys.lock().unwrap().push(ROTATED.into());
    let mut values = base_values();
    values["repository"] = json!("acme/web");
    values["autoCreatePR"] = json!(true);
    let rotated = hb
        .save(
            &who,
            "sample_agent",
            "shared",
            save(1, json!({"values": values, "credentials": {"action": "replace", "fields": {"api_key": ROTATED}}})),
        )
        .await
        .unwrap();
    assert_eq!(rotated["settings"]["revision"], 2);
    assert_eq!(rotated["settings"]["values"]["prTitlePrefix"], "[hoot]");
    service.keys.lock().unwrap().retain(|k| k != KEY);
    let fresh: OptionsRequest =
        serde_json::from_value(json!({"schema_revision": schema, "field": "organization"}))
            .unwrap();
    assert!(
        ha.options(&who, "sample_agent", "shared", fresh)
            .await
            .is_ok()
    );
    assert_eq!(
        service.calls.lock().unwrap().last().unwrap().2.as_deref(),
        Some(ROTATED)
    );
    // Unchanged secrets survive; clearing is explicit.
    let kept = store.vault("sample_agent:settings", "shared").unwrap();
    assert_eq!(kept["webhookSecret"].as_slice(), b"whsec-1");
    let cleared = ha
        .save(
            &who,
            "sample_agent",
            "shared",
            save(
                2,
                json!({"private": {"webhookSecret": {"action": "clear"}}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(cleared["settings"]["stored"]["webhookSecret"], false);

    // Isolation: another connection of the same plugin is independent.
    let other = ha.describe_plugin("sample_agent", "staging").await.unwrap();
    assert_eq!(other["settings"]["revision"], 0);
    assert_eq!(other["settings"]["credentials"]["sample_agent_key"], false);

    // Deletion needs the current revision and removes values and keys.
    assert_eq!(
        ha.disconnect(&who, "sample_agent", "shared", 2).await,
        Err(Error::Stale)
    );
    let gone = hb
        .disconnect(&who, "sample_agent", "shared", 3)
        .await
        .unwrap();
    assert_eq!(gone["settings"]["revision"], 0);
    assert!(store.vault("sample_agent_key", "shared").is_none());
    assert!(store.vault("sample_agent:settings", "shared").is_none());
    assert_eq!(
        store.audit(),
        [
            "setup.save.sample_agent.shared",
            "setup.save.sample_agent.shared",
            "setup.save.sample_agent.shared",
            "setup.delete.sample_agent.shared"
        ]
    );
}

/// A reader that claims every plugin but whose reads all fail, like a broker
/// whose provider is down.
struct Down;

#[async_trait::async_trait]
impl Reads for Down {
    async fn read(
        &self,
        _: &str,
        _: &str,
        _: &Map<String, Value>,
        _: Option<&Fields>,
    ) -> anyhow::Result<Value> {
        anyhow::bail!("provider said: down")
    }
}

#[tokio::test]
async fn entries_without_a_reader_stay_inactive() {
    // Until the broker serves a plugin, its entry is listed but inactive, so
    // the dashboard keeps the plugin's previous setup screen.
    let store = Memory::default();
    let replica = Replica::new(Arc::new(Unavailable));
    let host = replica.host(&store);
    let who = admin("s");
    let schema = revision(&replica.setup.registry);
    let described = host
        .describe_plugin("sample_agent", "shared")
        .await
        .unwrap();
    assert_eq!(described["active"], json!(false));
    let req: OptionsRequest =
        serde_json::from_value(json!({"schema_revision": schema, "field": "organization"}))
            .unwrap();
    assert_eq!(
        host.options(&who, "sample_agent", "shared", req).await,
        Err(Error::Inactive)
    );
    let save = save_req(
        json!({"revision": 0, "schema_revision": schema, "auth": "sample_agent_key", "values": base_values()}),
    );
    assert_eq!(
        host.save(&who, "sample_agent", "shared", save).await,
        Err(Error::Inactive)
    );
    assert!(store.audit().is_empty());
    let served = Replica::new(Arc::new(Down));
    let host = served.host(&store);
    let described = host
        .describe_plugin("sample_agent", "shared")
        .await
        .unwrap();
    assert_eq!(described["active"], json!(true));
}

#[tokio::test]
async fn refuses_unknown_inactive_and_unavailable_reads() {
    let store = Memory::default();
    let replica = Replica::new(Arc::new(Down));
    let host = replica.host(&store);
    let who = admin("s");
    let schema = revision(&replica.setup.registry);
    let req = || -> OptionsRequest {
        serde_json::from_value(json!({"schema_revision": schema, "field": "organization"})).unwrap()
    };
    assert_eq!(
        host.options(&who, "nope", "shared", req()).await,
        Err(Error::NotFound)
    );
    // The github fixture is listed but has no planner in this registry.
    let github = replica
        .setup
        .registry
        .entry("github")
        .unwrap()
        .revision
        .clone();
    let inactive: OptionsRequest =
        serde_json::from_value(json!({"schema_revision": github, "field": "channels"})).unwrap();
    assert_eq!(
        host.options(&who, "github", "shared", inactive).await,
        Err(Error::Inactive)
    );
    // A failed read fails closed with a generic error.
    assert_eq!(
        host.options(&who, "sample_agent", "shared", req()).await,
        Err(Error::Unavailable)
    );
    // The shared budget stops runaway option requests.
    let mut limited = false;
    for _ in 0..store::READS_PER_MINUTE {
        limited |= host.options(&who, "sample_agent", "shared", req()).await == Err(Error::Limited);
    }
    assert!(limited);
    store.reset_reads();
    // Without credentials, saving dynamic choices is refused before any read.
    let save = save_req(
        json!({"revision": 0, "schema_revision": schema, "auth": "sample_agent_key", "values": base_values()}),
    );
    assert!(matches!(
        host.save(&who, "sample_agent", "shared", save).await,
        Err(Error::Bad(_))
    ));
    assert!(
        !host::connection_ok("Shared") && !host::connection_ok("") && host::connection_ok("eu-1")
    );
}

#[tokio::test]
async fn private_values_follow_keep_clear_replace() {
    let setup = Setup::fixtures(Arc::new(Unavailable));
    let entry = setup.registry.entry("sample_agent").unwrap();
    let mut saved = values::Saved::default();
    saved.private.insert(
        "webhookSecret".into(),
        zeroize::Zeroizing::new(b"old".to_vec()),
    );
    let run = |private: Value| {
        let mut v = base_values();
        v["channel"] = json!("C1");
        values::validate(
            entry,
            &saved,
            Some("sample_agent_key"),
            v.as_object().unwrap().clone(),
            serde_json::from_value(private).unwrap(),
        )
    };
    let kept = run(json!({})).await.unwrap();
    assert_eq!(kept.private["webhookSecret"].as_slice(), b"old");
    let kept = run(json!({"webhookSecret": {"action": "keep"}}))
        .await
        .unwrap();
    assert_eq!(kept.private["webhookSecret"].as_slice(), b"old");
    assert!(
        run(json!({"webhookSecret": {"action": "clear"}}))
            .await
            .unwrap()
            .private
            .is_empty()
    );
    let new = run(json!({"webhookSecret": {"action": "replace", "value": "new"}}))
        .await
        .unwrap();
    assert_eq!(new.private["webhookSecret"].as_slice(), b"new");
    // Over the 256-byte limit, control characters, or an unknown action.
    assert!(
        run(json!({"webhookSecret": {"action": "replace", "value": "x".repeat(257)}}))
            .await
            .is_err()
    );
    assert!(
        run(json!({"webhookSecret": {"action": "replace", "value": "a\u{7}"}}))
            .await
            .is_err()
    );
    assert!(serde_json::from_value::<values::Private>(json!({"action": "reveal"})).is_err());
    // The renderer only ever sees presence.
    let shown = values::redacted(entry, &saved);
    assert_eq!(shown["stored"]["webhookSecret"], true);
    assert!(!shown.to_string().contains("old"));
}

/// The renderer's request and response fixtures (packages/sdk/fixtures/setup/api.json)
/// replayed against the host, so the documented contract cannot drift.
#[tokio::test]
async fn api_fixtures_match_the_host() {
    use axum::response::IntoResponse;
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../packages/sdk/fixtures/setup/api.json"
    ))
    .unwrap();
    let service = Service::with_keys(&["sk-example", "sk-rotated"]);
    let replica = Replica::new(service);
    let store = Memory::with_channels(&[("C1", "incidents")]);
    let host = replica.host(&store);
    let who = admin("session-1");
    let schema = revision(&replica.setup.registry);
    let mut candidate = String::new();
    for ex in fixture["exchanges"].as_array().unwrap() {
        let about = ex["about"].as_str().unwrap();
        let text = ex["request"]
            .to_string()
            .replace("<setup.revision>", &schema)
            .replace(
                "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10",
                if candidate.is_empty() {
                    "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10"
                } else {
                    &candidate
                },
            );
        let path = ex["path"].as_str().unwrap();
        let action = path.rsplit('/').next().unwrap();
        let result = match action {
            "sample_agent" => host.describe_plugin("sample_agent", "shared").await,
            "test" => {
                host.test(
                    &who,
                    "sample_agent",
                    "shared",
                    serde_json::from_str(&text).unwrap(),
                )
                .await
            }
            "options" => {
                host.options(
                    &who,
                    "sample_agent",
                    "shared",
                    serde_json::from_str(&text).unwrap(),
                )
                .await
            }
            "save" => {
                host.save(
                    &who,
                    "sample_agent",
                    "shared",
                    serde_json::from_str(&text).unwrap(),
                )
                .await
            }
            "disconnect" => {
                let req: Disconnect = serde_json::from_str(&text).unwrap();
                host.disconnect(&who, "sample_agent", "shared", req.revision)
                    .await
            }
            other => panic!("unknown route {other}"),
        };
        let (status, mut body) = match result {
            Ok(v) => (200, v),
            Err(e) => {
                let response = ApiError::from(e).into_response();
                let status = response.status().as_u16();
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                (status, serde_json::from_slice(&bytes).unwrap())
            }
        };
        assert_eq!(
            status,
            ex["status"].as_u64().unwrap() as u16,
            "{about}: {body}"
        );
        if action == "test" {
            candidate = body["candidate"].as_str().unwrap().to_owned();
            body["candidate"] = json!("6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10");
        }
        let Some(expected) = ex.get("response") else {
            continue;
        };
        if body.get("setup").is_some() {
            assert_eq!(body["setup"]["id"], "sample_agent");
            body["setup"] = json!({});
        }
        let expected: Value =
            serde_json::from_str(&expected.to_string().replace("<setup.revision>", &schema))
                .unwrap();
        assert_eq!(body, expected, "{about}");
    }
}

/// The HTTP API on PostgreSQL with two `App`s sharing one database, as two
/// replicas behind a load balancer without sticky sessions.
mod pg {
    use axum::{
        body::{Body, to_bytes},
        http::{HeaderMap, Request, StatusCode, header},
    };
    use sqlx::PgPool;
    use tower::ServiceExt;

    use super::*;
    use crate::{App, auth, fixtures};

    async fn replica(db: PgPool, service: Arc<Service>) -> App {
        let mut app = fixtures::app(db).await;
        app.setup = Arc::new(Setup::fixtures(service));
        app
    }

    async fn call(
        app: &App,
        headers: &HeaderMap,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        request.headers_mut().extend(headers.clone());
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let response = routes()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        // No response ever carries a stored or submitted secret.
        assert!(
            !data.to_string().contains("sk-") && !data.to_string().contains("whsec"),
            "{data}"
        );
        (status, data)
    }

    const PATH: &str = "/api/apps/setup/sample_agent";

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn two_replicas_serve_one_settings_api(db: PgPool) {
        let service = Service::with_keys(&[KEY, ROTATED]);
        let a = replica(db.clone(), service.clone()).await;
        let b = replica(db.clone(), service.clone()).await;
        sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
            VALUES ('T1',1,'C1','incidents',true,1,'mentions')")
            .execute(&db)
            .await
            .unwrap();
        let admin = auth::admin_headers(&a).await;
        let schema = revision(&a.setup.registry);

        // Admins only, with CSRF on every request that spends reads or writes.
        let (cookie, _) = auth::fixture_session(&a, "U2").await.unwrap();
        let mut member = HeaderMap::new();
        member.insert(header::COOKIE, cookie.parse().unwrap());
        assert_eq!(
            call(&a, &member, "GET", "/api/apps/setup", None).await.0,
            StatusCode::FORBIDDEN
        );
        let mut no_csrf = admin.clone();
        no_csrf.remove("x-csrf-token");
        let test = json!({"schema_revision": schema, "auth": "sample_agent_key", "fields": {"api_key": KEY}});
        assert_eq!(
            call(
                &a,
                &no_csrf,
                "POST",
                &format!("{PATH}/test"),
                Some(test.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (status, listed) = call(&b, &admin, "GET", "/api/apps/setup", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["plugins"][1]["setup"]["id"], "sample_agent");
        assert_eq!(
            call(&a, &admin, "GET", "/api/apps/setup?connection=Bad!", None)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&a, &admin, "GET", "/api/apps/setup/unknown", None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        // Test unsaved credentials on A, list options and save on B.
        let (status, passed) = call(&a, &admin, "POST", &format!("{PATH}/test"), Some(test)).await;
        assert_eq!(status, StatusCode::OK, "{passed}");
        let candidate = passed["candidate"].clone();
        let (status, page) = call(
            &b,
            &admin,
            "POST",
            &format!("{PATH}/options"),
            Some(json!({"schema_revision": schema, "field": "repository", "inputs": {"organization": "acme"}, "query": "api", "candidate": candidate})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["cursor"], "2");
        let body = |revision: i64, extra: Value| {
            let mut v = json!({"revision": revision, "schema_revision": schema, "auth": "sample_agent_key", "values": base_values()});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let first = body(
            0,
            json!({"candidate": candidate, "private": {"webhookSecret": {"action": "replace", "value": "whsec-1"}}}),
        );
        let second = body(
            0,
            json!({"credentials": {"action": "replace", "fields": {"api_key": ROTATED}}}),
        );
        let save = format!("{PATH}/save");
        let ((sa, _), (sb, _)) = tokio::join!(
            call(&a, &admin, "POST", &save, Some(first)),
            call(&b, &admin, "POST", &save, Some(second)),
        );
        assert!(
            matches!(
                (sa, sb),
                (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
            ),
            "{sa} {sb}"
        );
        let (_, saved) = call(&a, &admin, "GET", PATH, None).await;
        assert_eq!(saved["settings"]["revision"], 1);
        assert_eq!(saved["settings"]["credentials"]["sample_agent_key"], true);
        let stored: (String, Value) = sqlx::query_as(
            "SELECT schema_revision,settings FROM plugin_settings WHERE plugin_id='sample_agent'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(stored.0, schema);
        assert!(!stored.1.to_string().contains("sk-"));
        // The key is encrypted in plugin_credentials, never stored in plain text.
        let raw: Vec<Vec<u8>> = sqlx::query_scalar("SELECT ciphertext FROM plugin_credentials")
            .fetch_all(&db)
            .await
            .unwrap();
        assert!(!raw.is_empty() && raw.iter().all(|c| !c.windows(3).any(|w| w == b"sk-")));

        // Stale revision and rejected option on the other replica.
        assert_eq!(
            call(&b, &admin, "POST", &save, Some(body(0, json!({}))))
                .await
                .0,
            StatusCode::CONFLICT
        );
        let mut values = base_values();
        values["repository"] = json!("acme/secret-repo");
        assert_eq!(
            call(
                &b,
                &admin,
                "POST",
                &save,
                Some(body(1, json!({"values": values})))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        // Rotate on B; the next read on A uses the new key.
        let (status, _) = call(
            &b,
            &admin,
            "POST",
            &save,
            Some(body(
                1,
                json!({"credentials": {"action": "replace", "fields": {"api_key": KEY}}}),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &a,
            &admin,
            "POST",
            &format!("{PATH}/options"),
            Some(json!({"schema_revision": schema, "field": "organization"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            service.calls.lock().unwrap().last().unwrap().2.as_deref(),
            Some(KEY)
        );

        // Isolation by connection, then deletion with revision checks.
        let (_, staging) = call(
            &a,
            &admin,
            "GET",
            &format!("{PATH}?connection=staging"),
            None,
        )
        .await;
        assert_eq!(staging["settings"]["revision"], 0);
        let disconnect = format!("{PATH}/disconnect");
        assert_eq!(
            call(
                &a,
                &admin,
                "POST",
                &disconnect,
                Some(json!({"revision": 1}))
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let (status, gone) = call(
            &b,
            &admin,
            "POST",
            &disconnect,
            Some(json!({"revision": 2})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{gone}");
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugin_credentials WHERE plugin_id IN ('sample_agent_key','sample_agent:settings')",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(left, 0);
        let audit: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log WHERE action LIKE 'setup.%' ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(audit.last().unwrap(), "setup.delete.sample_agent.shared");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn candidates_are_session_bound_capped_and_expire(db: PgPool) {
        let app = replica(db.clone(), Service::with_keys(&[KEY])).await;
        let admin = auth::admin_headers(&app).await;
        let schema = revision(&app.setup.registry);
        let test = json!({"schema_revision": schema, "auth": "sample_agent_key", "fields": {"api_key": KEY}});
        let mut ids = Vec::new();
        for _ in 0..store::MAX_CANDIDATES {
            let (status, body) = call(
                &app,
                &admin,
                "POST",
                &format!("{PATH}/test"),
                Some(test.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            ids.push(body["candidate"].clone());
        }
        assert_eq!(
            call(&app, &admin, "POST", &format!("{PATH}/test"), Some(test))
                .await
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        sqlx::query("UPDATE plugin_setup_candidates SET expires_at=now()-interval '1 second'")
            .execute(&db)
            .await
            .unwrap();
        let (status, _) = call(
            &app,
            &admin,
            "POST",
            &format!("{PATH}/options"),
            Some(json!({"schema_revision": schema, "field": "organization", "candidate": ids[0]})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    async fn service(uri: axum::http::Uri, h: HeaderMap, body: String) -> axum::response::Response {
        use axum::response::IntoResponse;
        if h.values().any(|v| v.as_bytes().ends_with(b"denied")) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let value = match uri.path() {
            "/graphql" => {
                assert!(
                    h["authorization"]
                        .as_bytes()
                        .starts_with(b"fixture-secret-")
                );
                let request: Value = serde_json::from_str(&body).unwrap();
                assert!(
                    request["query"]
                        .as_str()
                        .unwrap()
                        .starts_with("query SetupTeams")
                );
                assert!(request["variables"]["limit"].is_number());
                json!({"data":{"teams":{"nodes":[{"id":"3f2b8a1e-5c6d-4e7f-8a9b-0c1d2e3f4a5b","name":"Platform","key":"PLT"}],"pageInfo":{"hasNextPage":false}}}})
            }
            "/api/v2/validate_keys" => {
                assert_eq!(h["dd-application-key"], "app");
                assert!(
                    h["dd-api-key"]
                        .to_str()
                        .unwrap()
                        .starts_with("fixture-secret")
                );
                json!({"status":"ok"})
            }
            "/mcp" => {
                assert!(
                    h["authorization"]
                        .as_bytes()
                        .starts_with(b"Sentry-Bearer fixture-secret-")
                );
                let request: Value = serde_json::from_str(&body).unwrap();
                let result = if request["method"] == "server/discover" {
                    json!({"resultType":"complete","capabilities":{"tools":{}},"ttlMs":60000,
                        "cacheScope":"public","acceptedVersion":"2026-07-28",
                        "supportedVersions":["2026-07-28","2025-11-25"]})
                } else {
                    assert_eq!(request["method"], "tools/call");
                    let args = &request["params"]["arguments"];
                    let payload = match request["params"]["name"].as_str().unwrap() {
                        "find_organizations" if args["cursor"] == "next" => {
                            json!({"organizations":[{"slug":"northstar"}],"hasMore":false,"nextCursor":null})
                        }
                        "find_organizations" => {
                            assert!(args.get("cursor").is_none());
                            json!({"organizations":[{"slug":"other"}],"hasMore":true,"nextCursor":"next"})
                        }
                        "find_projects" => {
                            assert_eq!(args["organizationSlug"], "northstar");
                            json!({"projects":[{"slug":"checkout"}],"hasMore":false,"nextCursor":null})
                        }
                        name => panic!("unexpected MCP tool {name}"),
                    };
                    json!({"content":[{"type":"text","text":payload.to_string()}]})
                };
                json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            }
            "/api/0/projects/northstar/checkout/environments/" => {
                assert!(
                    h["authorization"]
                        .as_bytes()
                        .starts_with(b"Bearer fixture-secret-")
                );
                json!([{"name":"production"}])
            }
            "/app/installations/7/access_tokens" => json!({"token":"installation-token"}),
            "/installation/repositories" => {
                json!({"repositories":[{"owner":{"login":"acme"},"name":"api","full_name":"acme/api","description":"API"}]})
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        };
        Json(value).into_response()
    }

    async fn bundled(db: PgPool, endpoint: &str) -> App {
        let mut app = fixtures::app(db).await;
        app.http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let setup = Arc::get_mut(&mut app.setup).unwrap();
        assert!(setup.reads.is_none());
        setup.endpoint = Some(endpoint.into());
        // Saving retests the shared credential through the worker broker.
        app.broker_endpoint = Some(endpoint.into());
        app
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn bundled_setup_across_replicas(db: PgPool) -> anyhow::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use rsa::{
            PrivateKey,
            pkcs1::{EncodeRsaPrivateKey, LineEnding},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(service))
                .await
                .unwrap()
        });
        let a = bundled(db.clone(), &endpoint).await;
        let b = bundled(db.clone(), &endpoint).await;
        let admin = auth::admin_headers(&a).await;
        sqlx::query("UPDATE workspace SET active=true,channel='C1'")
            .execute(&db)
            .await?;
        fixtures::activate_channel(&a).await;
        for (plugin, choice, values, private) in [
            (
                "datadog",
                "datadog_api_key",
                json!({"site":"datadoghq.eu"}),
                json!({"applicationKey":{"action":"replace","value":"app"}}),
            ),
            ("linear", "linear_api_key", json!({}), json!({})),
            (
                "sentry",
                "sentry_token",
                json!({"scope":"one","organization":"northstar","project":"checkout","environment":"production"}),
                json!({}),
            ),
            ("github", "github_app", json!({}), json!({})),
        ] {
            let path = format!("/api/apps/setup/{plugin}");
            let schema = &a.setup.registry.entry(plugin).unwrap().revision;
            let mut test = json!({"auth":choice,"schema_revision":schema});
            assert_ne!(
                call(
                    &a,
                    &HeaderMap::new(),
                    "POST",
                    &format!("{path}/test"),
                    Some(test.clone())
                )
                .await
                .0,
                StatusCode::OK
            );
            for round in 0..3 {
                let rev = crate::workspace(&a).await?.revision;
                let key = format!("fixture-secret-{round}");
                if plugin == "github" {
                    let mut connect =
                        json!({"auth":choice,"revision":rev,"schema_revision":schema});
                    if round != 2 {
                        let pem = PrivateKey::new(&mut rand10::rng(), 2048)?
                            .to_pkcs1_pem(LineEnding::LF)?;
                        connect["fields"] = json!({"app_id":"123","slug":"hoot-team","owner":"acme","private_key":STANDARD.encode(pem.as_bytes())});
                    }
                    let (status, data) = call(
                        &a,
                        &admin,
                        "POST",
                        &format!("{path}/connect"),
                        Some(connect),
                    )
                    .await;
                    assert_eq!(status, StatusCode::OK, "{data}");
                    let location = data["location"].as_str().unwrap();
                    let state = location.rsplit('/').next().unwrap();
                    for (url, expected) in [
                        (
                            location.to_owned(),
                            "https://github.com/apps/hoot-team/installations/new",
                        ),
                        (
                            format!(
                                "/auth/github/callback?installation_id=7&setup_action=install&state={state}"
                            ),
                            "/?github=connected",
                        ),
                    ] {
                        let res = crate::web::router(b.clone())
                            .oneshot(
                                Request::get(url)
                                    .header(header::COOKIE, &admin[header::COOKIE])
                                    .body(Body::empty())?,
                            )
                            .await?;
                        assert!(
                            res.headers()[header::LOCATION]
                                .to_str()?
                                .starts_with(expected)
                        );
                    }
                } else {
                    test["values"] = values.clone();
                    test["private"] = private.clone();
                    let mut input = test.clone();
                    input["fields"] = json!({"api_key":"denied"});
                    assert_eq!(
                        call(
                            &a,
                            &admin,
                            "POST",
                            &format!("{path}/test"),
                            Some(input.clone())
                        )
                        .await
                        .0,
                        StatusCode::BAD_GATEWAY
                    );
                    input["fields"] = json!({"api_key":key});
                    let (status, data) =
                        call(&a, &admin, "POST", &format!("{path}/test"), Some(input)).await;
                    assert_eq!(status, StatusCode::OK, "{plugin} {data}");
                    let save = json!({"auth":choice,"schema_revision":schema,"revision":rev,"candidate":data["candidate"],"values":values,"private":private});
                    let (status, data) =
                        call(&b, &admin, "POST", &format!("{path}/save"), Some(save)).await;
                    assert_eq!(status, StatusCode::OK, "{plugin} {data}");
                    assert!(crate::settings::secret(&a, plugin).await?.starts_with(&key));
                }
                let (_, state) = call(&a, &admin, "GET", &path, None).await;
                assert_eq!(state["connected"], true, "{plugin}");
                assert!(!state.to_string().contains("fixture-secret"));
                assert_eq!(state["channels"][0]["approved"], round == 1, "{plugin}");
                let (status, res) = call(
                    &b,
                    &admin,
                    "POST",
                    &format!("{path}/test"),
                    Some(test.clone()),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{plugin} {res}");
                if plugin == "github" {
                    assert_eq!(
                        res,
                        json!({"ok":true,"repositories":["acme/api"],"possibly_more":false})
                    );
                }
                if round == 0 {
                    sqlx::query("UPDATE channel_settings SET pending_sources=array_remove(pending_sources,$1) WHERE channel='C1'").bind(plugin).execute(&db).await?;
                } else if round == 1 {
                    let (status, _) = call(
                        &b,
                        &admin,
                        "POST",
                        &format!("{path}/disconnect"),
                        Some(json!({"revision":state["settings"]["revision"]})),
                    )
                    .await;
                    assert_eq!(status, StatusCode::OK);
                    assert!(crate::settings::secret(&a, plugin).await.is_err());
                }
            }
        }
        server.abort();
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn shared_oauth_return_survives_restart_and_denial(db: PgPool) -> anyhow::Result<()> {
        let app = fixtures::app(db.clone()).await;
        let headers = auth::admin_headers(&app).await;
        for (plugin, choice, values) in [
            ("linear", "linear", json!({"writes":true})),
            ("github", "github_oauth", json!({"owner":"acme"})),
        ] {
            for granted in [false, true] {
                let rev = crate::workspace(&app).await?.revision;
                let input = json!({"revision":rev,"schema_revision":app.setup.registry.entry(plugin).unwrap().revision,"auth":choice,"values":values});
                let (status, reply) = call(
                    &app,
                    &headers,
                    "POST",
                    &format!("/api/apps/setup/{plugin}/connect"),
                    Some(input),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{reply}");
                let path = reply["location"].as_str().unwrap();
                let restarted = fixtures::app(db.clone()).await;
                let get = |path: &str| {
                    crate::web::router(restarted.clone()).oneshot(
                        Request::get(path)
                            .header(header::COOKIE, &headers[header::COOKIE])
                            .body(Body::empty())
                            .unwrap(),
                    )
                };
                let result = get(path).await?;
                let redirect = url::Url::parse(result.headers()[header::LOCATION].to_str()?)?;
                let state = redirect
                    .query_pairs()
                    .find(|(key, _)| key == "state")
                    .unwrap()
                    .1;
                let code = if granted {
                    "code=good"
                } else {
                    "error=access_denied"
                };
                let callback = format!("/auth/{plugin}/callback?state={state}&{code}");
                let target = if granted { "connected" } else { "failed" };
                assert_eq!(
                    get(&callback).await?.headers()[header::LOCATION],
                    format!("/?{plugin}={target}")
                );
                assert_eq!(
                    get(&callback).await?.headers()[header::LOCATION],
                    format!("/?{plugin}=failed")
                );
                assert_eq!(
                    crate::workspace(&app).await?.revision,
                    rev + i64::from(granted)
                );
            }
        }
        Ok(())
    }
}
