use super::*;

#[derive(Serialize)]
pub(crate) struct Note {
    #[serde(skip)]
    pub root: String,
    pub text: String,
}

impl Note {
    pub async fn save(&self, app: &App, job: &Job, db: &mut PgConnection) -> Result<()> {
        let scope = Scope {
            team_id: job.team_id.clone(),
            generation: job.generation,
            channel: job.channel.clone(),
            root: self.root.clone(),
            scope_revision: job.scope_revision,
            access_scope: Value::Null,
        };
        let id = Uuid::new_v4();
        let sealed = seal(
            app,
            &scope.aad(app, ("daily", id))?,
            &serde_json::to_vec(self)?,
        )?;
        sqlx::query(
            "INSERT INTO memory_history (id,team_id,generation,channel,root,scope_revision,sealed)
            VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(id)
        .bind(&scope.team_id)
        .bind(scope.generation)
        .bind(&scope.channel)
        .bind(&scope.root)
        .bind(scope.scope_revision)
        .bind(sealed)
        .execute(db)
        .await?;
        Ok(())
    }
}
