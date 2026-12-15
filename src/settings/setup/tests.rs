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
#[derive(Default)]
struct Service {
    keys: Mutex<Vec<String>>,
    calls: Mutex<Vec<(String, Map<String, Value>, Option<String>)>>,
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
            reads: &*self.setup.reads,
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
        let step = crate::plugins::run(planner, input.clone()).await.unwrap();
        assert_eq!(step["read"]["options"], ex["args"], "{}", ex["about"]);
        let mut input = input;
        input["results"] = json!([ex["result"]]);
        let done = crate::plugins::run(planner, input).await.unwrap();
        let data = done["done"]["data"].as_object().unwrap().clone();
        let (options, cursor) = host::options(source, data).unwrap();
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

    // Concurrent first saves from both replicas: exactly one wins.
    let save = |rev: i64, extra: Value| {
        let mut v = json!({"revision": rev, "schema_revision": schema, "auth": "sample_agent_key", "values": base_values()});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        save_req(v)
    };
    let (ra, rb) = tokio::join!(
        ha.save(&who, "sample_agent", "shared", save(0, json!({"candidate": candidate, "private": {"webhookSecret": {"action": "replace", "value": "whsec-1"}}}))),
        hb.save(&who, "sample_agent", "shared", save(0, json!({"credentials": {"action": "replace", "fields": {"api_key": KEY}}}))),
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

#[tokio::test]
async fn refuses_unknown_inactive_and_unavailable_reads() {
    let store = Memory::default();
    let replica = Replica::new(Arc::new(Unavailable));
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
    // Without the broker, reads fail closed with a generic error.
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

#[test]
fn private_values_follow_keep_clear_replace() {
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
    let kept = run(json!({})).unwrap();
    assert_eq!(kept.private["webhookSecret"].as_slice(), b"old");
    let kept = run(json!({"webhookSecret": {"action": "keep"}})).unwrap();
    assert_eq!(kept.private["webhookSecret"].as_slice(), b"old");
    assert!(
        run(json!({"webhookSecret": {"action": "clear"}}))
            .unwrap()
            .private
            .is_empty()
    );
    let new = run(json!({"webhookSecret": {"action": "replace", "value": "new"}})).unwrap();
    assert_eq!(new.private["webhookSecret"].as_slice(), b"new");
    // Over the 256-byte limit, control characters, or an unknown action.
    assert!(
        run(json!({"webhookSecret": {"action": "replace", "value": "x".repeat(257)}})).is_err()
    );
    assert!(run(json!({"webhookSecret": {"action": "replace", "value": "a\u{7}"}})).is_err());
    assert!(serde_json::from_value::<values::Private>(json!({"action": "reveal"})).is_err());
    // The renderer only ever sees presence.
    let shown = values::redacted(entry, &saved);
    assert_eq!(shown["stored"]["webhookSecret"], true);
    assert!(!shown.to_string().contains("old"));
}
