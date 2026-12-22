use super::*;
use std::time::Duration;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(crate) struct Claim {
    plugin_id: String,
    publisher: String,
    release: String,
    digest: String,
    token: Uuid,
}

pub(crate) async fn claim(app: &App) -> Result<Option<Claim>> {
    Ok(sqlx::query_as("WITH ready AS (
      SELECT i.team_id,i.plugin_id,i.revision,v.publisher,v.release,v.digest
      FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
      JOIN workspace w USING(team_id)
      LEFT JOIN plugin_checks c USING(team_id,plugin_id,publisher)
      WHERE i.team_id=$1 AND w.generation=$2 AND i.state<>'removed' AND v.reviewed
        AND v.source='archive' AND v.publisher LIKE '%:%'
        AND (c.due IS NULL OR c.due<=now() OR c.revision<>i.revision OR c.generation<>$2)
      ORDER BY c.due NULLS FIRST,i.plugin_id LIMIT 1
    ), taken AS (
      INSERT INTO plugin_checks AS c(team_id,plugin_id,publisher,generation,revision,token,due)
      SELECT team_id,plugin_id,publisher,$2,revision,$3,now()+interval '2 minutes' FROM ready
      ON CONFLICT(team_id,plugin_id,publisher) DO UPDATE SET
        revision=excluded.revision,generation=$2,token=$3,due=excluded.due,
        candidate=CASE WHEN (c.revision,c.generation)=(excluded.revision,$2) THEN c.candidate END,
        evidence=CASE WHEN (c.revision,c.generation)=(excluded.revision,$2) THEN c.evidence END,
        failures=CASE WHEN (c.revision,c.generation)=(excluded.revision,$2) THEN c.failures ELSE 0 END
      WHERE c.due<=now() OR c.revision<excluded.revision OR c.generation<$2
      RETURNING plugin_id,token
    ) SELECT ready.*,token FROM ready JOIN taken USING(plugin_id)")
    .bind(&app.config.team_id).bind(app.config.generation).bind(Uuid::new_v4()).fetch_optional(&app.db).await?)
}

async fn check(app: &App, c: &Claim) -> Result<Option<(Version, Value)>> {
    let (source, name) = c.publisher.split_once(':').context("source")?;
    let (bytes, evidence) = release::fetch(app, source, name, "").await?;
    if hash(&bytes) == c.digest {
        return Ok(None);
    }
    let v = dashboard::candidate(c.publisher.clone(), bytes).await?;
    ensure!(
        v.plugin_id == c.plugin_id && v.release != c.release,
        "changed release"
    );
    // Never offer a candidate that staging would refuse for its signature.
    // The evidence keeps the detached signature for that later check.
    let detached = dashboard::fetched_signature(&mut evidence.clone());
    let signed_before = signed_before(
        &mut *app.db.acquire().await?,
        &app.config.team_id,
        &v.plugin_id,
    )
    .await?;
    app.config
        .plugin_signatures
        .admit(
            &v.publisher,
            &v.payload,
            detached.as_deref().map(signature::Proof::Detached),
            signed_before,
        )
        .inspect_err(|reason| reason.log(&v.plugin_id))?;
    let numbers = |s: &str| {
        s.split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
    };
    if numbers(&v.release)? <= numbers(&c.release)? {
        return Ok(None);
    }
    let altered:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM plugin_versions WHERE team_id=$1 AND plugin_id=$2 AND release=$3 AND (release_source_digest<>$4 OR publisher<>$5))")
        .bind(&app.config.team_id).bind(&c.plugin_id).bind(&v.release).bind(&v.digest).bind(&v.publisher).fetch_one(&app.db).await?;
    ensure!(!altered, "altered release");
    Ok(Some((v, evidence)))
}

pub(crate) async fn poll(app: &App, c: Claim) -> Result<bool> {
    let result = tokio::time::timeout(Duration::from_secs(85), check(app, &c))
        .await
        .ok()
        .and_then(Result::ok);
    let update = result.as_ref().and_then(Option::as_ref);
    let mut tx = app.db.begin().await?;
    let team = &app.config.team_id;
    let changed=sqlx::query("UPDATE plugin_checks c SET token=NULL,
        failures=CASE WHEN $5 THEN 0 ELSE least(failures+1,8) END,
        due=now()+CASE WHEN $5 THEN interval '6 hours' ELSE interval '15 minutes'*(1<<least(failures,6)) END,
        candidate=CASE WHEN $5 THEN $6 ELSE candidate END,
        evidence=CASE WHEN $5 THEN $7 ELSE evidence END
      FROM plugin_installations i JOIN workspace w USING(team_id)
      WHERE c.team_id=$1 AND c.plugin_id=$2 AND c.publisher=$3 AND c.token=$4 AND c.due>clock_timestamp()
        AND i.team_id=c.team_id AND i.plugin_id=c.plugin_id AND i.revision=c.revision AND w.generation=c.generation")
        .bind(team).bind(&c.plugin_id).bind(&c.publisher).bind(c.token).bind(result.is_some())
        .bind(update.map(|(v,_)|&v.payload)).bind(update.map(|(_,e)|e)).execute(&mut *tx).await?.rows_affected();
    if changed == 0 {
        return Ok(false);
    }
    if let Some((v, _)) = update {
        sqlx::query("INSERT INTO plugin_notices(team_id,plugin_id,publisher,release,digest) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(team).bind(&c.plugin_id).bind(&c.publisher).bind(&v.release).bind(&v.digest).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn scheduler(app: App) {
    loop {
        let run = async {
            if let Some(c) = claim(&app).await? {
                poll(&app, c).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if run.await.is_err() {
            tracing::warn!(event = "plugins.poll", "Plugin update check deferred");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
