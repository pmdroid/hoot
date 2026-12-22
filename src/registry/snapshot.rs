use super::*;
use crate::{agent::Catalog, settings::setup::manifest::Registry};
use sqlx::{PgConnection, postgres::PgListener};
use tokio::time::{Duration, sleep};

pub(crate) struct Portable {
    pub access: Arc<broker::Registry>,
    pub planner: plugins::Planner,
    pub digest: String,
    pub revision: i64,
}

pub(crate) struct Snapshot {
    pub tools: Arc<Catalog>,
    #[cfg(test)]
    pub skills: BTreeMap<String, Value>,
    pub setup: Arc<Registry>,
    pub installed: BTreeMap<String, Arc<Portable>>,
    key: Key,
}

type Key = Vec<(String, String, i64)>;
#[derive(Default)]
pub(crate) struct Cache(tokio::sync::Mutex<Option<Arc<Snapshot>>>);

pub(super) async fn check(v: &Version, data: &Value) -> Result<Option<Arc<broker::Registry>>> {
    ensure!(v.reviewed, "unreviewed plugin");
    if v.source == "embedded" {
        return Ok(None);
    }
    ensure!(!retired_paws(data), RETIRED_PAWS);
    let approvals = broker::policy::parse(&v.access_approval().to_string())?;
    let manifest = broker::manifest::parse(&data["manifest.json"]["access"].to_string())?;
    let access = broker::Registry::new(manifest, &approvals);
    let declaration = access.get(&v.plugin_id)?;
    ensure!(
        declaration.connection.is_none()
            && !matches!(
                declaration.credential,
                broker::manifest::Credential::HostAuthorization { .. }
            ),
        "host credentials require an embedded release"
    );
    plugins::check_registration(data["plugin.js"].as_str().context("missing planner")?).await?;
    Ok(Some(Arc::new(access)))
}

async fn build(db: &mut PgConnection, team: &str, key: Key) -> Result<Snapshot> {
    let mut providers = Vec::new();
    let mut entries = Vec::new();
    let mut icons = BTreeMap::new();
    let mut installed = BTreeMap::new();
    let mut auth = BTreeMap::new();
    let mut skills = BTreeMap::new();
    for (id, digest, revision) in &key {
        let v = sqlx::query_as::<_, Version>(
            "SELECT * FROM plugin_versions WHERE team_id=$1 AND plugin_id=$2 AND digest=$3",
        )
        .bind(team)
        .bind(id)
        .bind(digest)
        .fetch_one(&mut *db)
        .await?;
        if super::retired(&v) {
            // A bundle this build no longer ships, such as Linear. Its rows
            // stay for an older build; this one offers nothing from it.
            continue;
        }
        let data = v.validate()?;
        ensure!(
            v.source == "embedded" || !destination::unresolved(&data),
            "unconfigured plugin destination"
        );
        let m = &data["manifest.json"];
        providers.extend(
            m["tools"]["providers"]
                .as_array()
                .context("missing providers")?
                .iter()
                // The archive validator permits an empty provider only for a
                // notification origin; do not register it with the tool host.
                .filter(|p| p["tools"].as_array().is_none_or(|tools| !tools.is_empty()))
                .cloned(),
        );
        if let Some(entry) = m["setup"]["plugins"].get(0) {
            for choice in entry["auth"].as_array().context("auth choices")? {
                let name = choice["id"].as_str().context("credential identity")?;
                ensure!(
                    auth.insert(name.to_owned(), id).is_none(),
                    "credential identity collision"
                );
                if v.source != "embedded" {
                    ensure!(name == id, "credential must use plugin identity");
                }
            }
            if let Some(icon) = data["icon.rgba"].as_str() {
                icons.insert(id.clone(), icon.to_owned());
            }
            entries.push(entry.clone());
        }
        ensure!(m["skills"]["plugin"] == *id, "missing plugin skills");
        skills.insert(id.clone(), m["skills"].clone());
        if let Some(access) = check(&v, &data).await? {
            let planner = plugins::Planner::new(id, data["plugin.js"].as_str().unwrap());
            installed.insert(
                id.clone(),
                Arc::new(Portable {
                    access,
                    planner,
                    digest: digest.clone(),
                    revision: *revision,
                }),
            );
        }
    }
    let mut setup = Registry::load(
        &json!({"version":1,"plugins":entries}).to_string(),
        include!(concat!(env!("OUT_DIR"), "/planners.rs")),
    )?;
    for (id, p) in &installed {
        setup.install(
            id,
            p.planner.clone(),
            &p.digest,
            p.revision,
            icons.remove(id),
        )?;
    }
    let text = json!({"version":2,"providers":providers}).to_string();
    let guides = json!({"version":1,"tools_sha256":hash(text.as_bytes()),"plugins":skills.values()
        .filter(|bundle| bundle["skills"].as_array().is_none_or(|items| !items.is_empty()))
        .collect::<Vec<_>>()});
    let access = broker::Registry::runtime(|id| skills.contains_key(id), &installed)?;
    let tools = Arc::new(
        Catalog::build(&text, access, &installed)?.with_skills(&text, &guides.to_string())?,
    );
    Ok(Snapshot {
        key,
        #[cfg(test)]
        skills,
        tools,
        setup: Arc::new(setup),
        installed,
    })
}

const ACTIVE: &str = "SELECT plugin_id,digest,revision FROM plugin_installations WHERE team_id=$1 AND state='enabled' ORDER BY plugin_id";
pub(super) async fn validate(tx: &mut Tx<'_>, team: &str) -> Result<()> {
    let key = sqlx::query_as(ACTIVE)
        .bind(team)
        .fetch_all(&mut **tx)
        .await?;
    build(tx, team, key).await?;
    Ok(())
}

pub(crate) async fn load(app: &App, job: Option<&crate::Job>) -> Result<Arc<Snapshot>> {
    let team = &app.config.team_id;
    let mut db = app.db.acquire().await?;
    let key: Key = match job {
        None => {
            sqlx::query_as(ACTIVE)
                .bind(team)
                .fetch_all(&mut *db)
                .await?
        }
        Some(j) => {
            sqlx::query_as(
                "SELECT p.plugin_id,p.digest,p.revision FROM plugin_pins p
             JOIN plugin_installations i USING(team_id,plugin_id,epoch)
             WHERE p.team_id=$1 AND p.run_id=$2 AND i.state='enabled' ORDER BY p.plugin_id",
            )
            .bind(team)
            .bind(j.id)
            .fetch_all(&mut *db)
            .await?
        }
    };
    let mut cache = app.registry.0.lock().await;
    if let Some(found) = cache.as_ref().filter(|s| s.key == key) {
        return Ok(found.clone());
    }
    let snapshot = build(&mut db, team, key).await?;
    #[cfg(test)]
    let snapshot = {
        let mut snapshot = snapshot;
        Arc::get_mut(&mut snapshot.tools)
            .unwrap()
            .endpoint
            .clone_from(&app.tools.endpoint);
        snapshot
    };
    let snapshot = Arc::new(snapshot);
    *cache = Some(snapshot.clone());
    Ok(snapshot)
}

async fn watch(app: &App, worker: uuid::Uuid) -> Result<()> {
    let mut listener = PgListener::connect_with(&app.db).await?;
    listener.listen("hoot_plugins").await?;
    loop {
        let result = load(app, None).await;
        let revisions = result.as_ref().ok().map(|view| {
            json!(
                view.key
                    .iter()
                    .map(|(id, _, rev)| (id, *rev))
                    .collect::<BTreeMap<_, _>>()
            )
        });
        sqlx::query(
            "INSERT INTO plugin_workers(team_id,worker,revisions) VALUES($1,$2,$3)
            ON CONFLICT(team_id,worker) DO UPDATE SET revisions=excluded.revisions,seen=now()",
        )
        .bind(&app.config.team_id)
        .bind(worker)
        .bind(revisions)
        .execute(&app.db)
        .await?;
        result?;
        tokio::select! {
            r=listener.try_recv()=>{r?.context("listener disconnected")?;}
            _=sleep(Duration::from_secs(30))=>{}
        }
    }
}

pub async fn listen(app: App) {
    let worker = uuid::Uuid::new_v4();
    loop {
        if watch(&app, worker).await.is_err() {
            tracing::warn!(
                event = "plugin.registry",
                outcome = "retry",
                "registry reconciliation failed"
            );
            sleep(Duration::from_secs(2)).await;
        }
    }
}
