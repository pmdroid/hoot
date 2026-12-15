use super::*;
use crate::registry;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub id: String,
    revision: i64,
    connection: i64,
}

impl Selection {
    pub async fn check(&self, app: &App) -> Result<(), ApiError> {
        let view = registry::load(app, None).await?;
        let plugin = view
            .installed
            .get(&self.id)
            .filter(|p| p.revision == self.revision)
            .ok_or_else(stale)?;
        let entry = view.setup.entry(&self.id).ok_or_else(stale)?;
        let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM plugin_settings WHERE team_id=$1 AND plugin_id=$2 AND connection_id='shared' AND revision=$3 AND schema_revision=$4)")
            .bind(&app.config.team_id).bind(&self.id).bind(self.connection).bind(&entry.revision).fetch_one(&app.db).await?;
        if !ready {
            return Err(ApiError::bad(
                "Review and save the current plugin settings before sharing.",
            ));
        }
        if let Some(op) = entry.test_operation() {
            let broker = plugin.broker(app, &self.id, None);
            #[cfg(test)]
            let broker = match &app.setup.endpoint {
                Some(base) => broker.with_rewrite(base),
                None => broker,
            };
            broker
                .setup_read(&self.id, "shared", op, json!({}), None)
                .await
                .map_err(|_| {
                    ApiError::bad("Test the saved plugin connection before sharing it.")
                })?;
        }
        Ok(())
    }

    pub async fn grant(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        w: &Workspace,
    ) -> Result<(), ApiError> {
        let (payload,revision,settings):(Vec<u8>,i64,Value)=sqlx::query_as("SELECT v.payload,c.revision,s.settings
            FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
            JOIN plugin_settings s USING(team_id,plugin_id)
            JOIN plugin_credentials c USING(team_id,plugin_id,connection_id)
            WHERE team_id=$1 AND plugin_id=$2 AND i.revision=$3 AND i.state='enabled' AND v.source='archive'
            AND connection_id='shared' AND s.revision=$4 LIMIT 1")
            .bind(&w.team_id).bind(&self.id).bind(self.revision).bind(self.connection)
            .fetch_optional(&mut **tx).await?.ok_or_else(stale)?;
        let data: Value = serde_json::from_slice(&payload).map_err(|_| stale())?;
        let m = &data["manifest.json"];
        let access = crate::broker::manifest::parse(&m["access"].to_string())?;
        let declaration = access.plugins.first().ok_or_else(stale)?;
        let resource = declaration
            .route_params(&settings)
            .map(Value::Object)
            .map_err(|_| ApiError::bad("Check the plugin route settings before sharing."))?;
        let mut caps = Vec::new();
        for tool in m["tools"]["providers"][0]["tools"]
            .as_array()
            .ok_or_else(stale)?
        {
            let op = tool["operation"].as_str().ok_or_else(stale)?;
            if tool["access"] == "read"
                && declaration
                    .operations
                    .get(op)
                    .is_some_and(|o| o.supports(&resource))
            {
                caps.extend(
                    serde_json::from_value::<Vec<String>>(tool["capabilities"].clone())
                        .map_err(|_| stale())?,
                );
            }
        }
        caps.sort();
        caps.dedup();
        if caps.is_empty() {
            return Err(ApiError::bad("No read tools support this channel scope."));
        }
        sqlx::query("INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,operation,resource,capabilities,connection_revision,approved)
            VALUES($1,$2,$3,$4,$5,'shared','read',$8,$6,$7,true)
            ON CONFLICT(team_id,generation,channel,plugin_id,connection_id,operation)
            DO UPDATE SET scope_revision=$4,capabilities=$6,connection_revision=$7,resource=$8,approved=true,updated_at=now()
            WHERE channel_grants.origin='plugin' RETURNING 1")
            .bind(&w.team_id).bind(w.generation).bind(&w.channel).bind(w.scope_revision).bind(&self.id).bind(caps).bind(revision).bind(resource)
            .fetch_optional(&mut **tx).await?.ok_or_else(stale)?;
        Ok(())
    }
}
