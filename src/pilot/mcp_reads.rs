//! The administrator-reviewed read list of an installed MCP connection.
use super::*;
use crate::broker::mcp::{catalog_review::Tool, reads};
use uuid::Uuid;

const ENDPOINT: &str = "https://mcp.fixture.example/mcp";

async fn approval(p: &Pilot) -> Result<Value> {
    let mut request = Request::get("/api/apps/setup/docs/mcp-tools/approval").body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 8192).await?;
    Ok(serde_json::from_slice::<Value>(&bytes)?["approval"].take())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn reviewed_reads_come_only_from_a_current_approval_that_opens(db: PgPool) -> Result<()> {
    let mut p = Pilot::fresh(db.clone()).await?;
    let team = p.app.config.team_id.clone();
    for setup in [
        "INSERT INTO plugin_versions SELECT $1,'docs',encode(sha256('fixture'::bytea),'hex'),
            'fixture'::bytea,'fixture','1','archive',true,'{}'",
        "INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled'
            FROM plugin_versions WHERE team_id=$1 AND plugin_id='docs'",
        "INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,
            auth_choice,settings,updated_by)
            VALUES ($1,'docs','shared',1,repeat('b',64),'docs','{}','U1')",
        "INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,
            nonce,ciphertext)
            VALUES ($1,'docs','shared','credential',1,'key1',decode(repeat('00',24),'hex'),
            decode(repeat('ab',16),'hex'))",
    ] {
        sqlx::query(setup).bind(&team).execute(&db).await?;
    }
    let tools: Vec<Tool> = serde_json::from_value(json!([
        {"name":"search","description":"Search the docs","input_schema":{"type":"object"},
         "untrusted_annotations":{"readOnlyHint":true}},
        {"name":"fetch","description":"Fetch one page","input_schema":{"type":"object"}},
        {"name":"hinted","description":"Says it only reads","input_schema":{"type":"object"},
         "untrusted_annotations":{"readOnlyHint":true}},
        {"name":"purge","description":"Purge a page","input_schema":{"type":"object"},
         "untrusted_annotations":{"destructiveHint":true}},
    ]))?;
    // An older record may hold a read mark the server's hint refutes.
    let marks = ["read", "read", "write", "read"];
    let entries: Vec<_> = tools
        .iter()
        .zip(marks)
        .map(|(tool, access)| json!({"tool":tool,"access":access}))
        .collect();
    let id = Uuid::new_v4();
    let fingerprint = "c".repeat(64);
    let snapshot = serde_json::to_vec(
        &json!({"endpoint":ENDPOINT,"fingerprint":fingerprint,"tools":entries}),
    )?;
    let sealed = crate::visuals::seal(&p.app.config, id, "external_mcp_tools/v1", &snapshot)?;
    sqlx::query(
        "INSERT INTO mcp_tool_catalog_approvals
          (id,team_id,generation,plugin_id,connection_id,install_revision,bundle_digest,
           setup_revision,settings_revision,credential_revision,settings_instance,
           credential_instance,endpoint,fingerprint,tool_count,read_count,key_id,snapshot,actor)
         SELECT $1,i.team_id,$2,i.plugin_id,s.connection_id,i.revision,i.digest,s.schema_revision,
           s.revision,c.revision,extract(epoch FROM s.updated_at)::text,
           encode(sha256(convert_to(jsonb_build_array(jsonb_build_array(c.field_name,c.key_id,
             encode(c.nonce,'hex')))::text,'UTF8')),'hex'),
           $3,$4,4,3,$5,$6,'U1'
         FROM plugin_installations i JOIN plugin_settings s USING(team_id,plugin_id)
         JOIN plugin_credentials c USING(team_id,plugin_id,connection_id)
         WHERE i.team_id=$7 AND i.plugin_id='docs'",
    )
    .bind(id)
    .bind(p.app.config.generation)
    .bind(ENDPOINT)
    .bind(&fingerprint)
    .bind(&p.app.config.key_id)
    .bind(sealed)
    .bind(&team)
    .execute(&db)
    .await?;

    let reviews = crate::settings::setup::reviewed_reads(&p.app).await;
    let pins = [0, 1, 3].map(|i| (tools[i].name.clone(), tools[i].pin()));
    assert_eq!(
        reviews,
        [(
            "docs".to_owned(),
            reads::Review {
                id,
                endpoint: ENDPOINT.into(),
                reads: pins.into(),
            }
        )]
        .into()
    );
    assert!(crate::settings::setup::review_current(&p.app, id).await);

    // The summary lists every tool with the server's hint and what a call does.
    let shown = approval(&p).await?;
    assert_eq!(
        (&shown["tool_count"], &shown["read_count"]),
        (&json!(4), &json!(3))
    );
    assert_eq!(
        shown["read_list"],
        json!([
            {"name":"search","hint":"read_only","read":true,"source":"server"},
            {"name":"fetch","hint":"none","read":true,"source":"approval"},
            {"name":"hinted","hint":"read_only","read":true,"source":"server"},
            {"name":"purge","hint":"destructive","read":false},
        ])
    );
    p.app.config = Arc::new(Config {
        mcp_reads: reads::policy(
            r#"{"docs":{"endpoint":"https://mcp.fixture.example/mcp","reads":["hinted","purge"]}}"#,
        )?,
        ..fixtures::config()
    });
    let listed = approval(&p).await?;
    assert_eq!(
        listed["read_list"][2],
        json!({"name":"hinted","hint":"read_only","read":true,"source":"server"})
    );
    assert_eq!(listed["read_list"][3]["read"], false);

    // A record that no longer matches its sealed snapshot grants nothing.
    let count = "UPDATE mcp_tool_catalog_approvals SET read_count=$1 WHERE id=$2";
    sqlx::query(count).bind(2).bind(id).execute(&db).await?;
    assert!(
        crate::settings::setup::reviewed_reads(&p.app)
            .await
            .is_empty()
    );
    assert_eq!(approval(&p).await?["read_list"], json!([]));
    sqlx::query(count).bind(3).bind(id).execute(&db).await?;
    assert_eq!(
        crate::settings::setup::reviewed_reads(&p.app).await.len(),
        1
    );

    // Reconnecting the app ends the approval, and with it every reviewed read.
    sqlx::query("UPDATE plugin_credentials SET nonce=decode(repeat('01',24),'hex') WHERE team_id=$1 AND plugin_id='docs'")
        .bind(&team)
        .execute(&db)
        .await?;
    assert!(
        crate::settings::setup::reviewed_reads(&p.app)
            .await
            .is_empty()
    );
    assert!(!crate::settings::setup::review_current(&p.app, id).await);
    assert!(approval(&p).await?.is_null());
    Ok(())
}
