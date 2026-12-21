-- Run only against a disposable database with all migrations applied.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('McpCatalogTest',1,true);
INSERT INTO plugin_versions SELECT 'McpCatalogTest','docs',encode(sha256('fixture'::bytea),'hex'),
'fixture'::bytea,'fixture','1','archive',true,'{}';
INSERT INTO plugin_installations SELECT team_id,plugin_id,digest,1,1,'enabled'
FROM plugin_versions WHERE team_id='McpCatalogTest';
INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,
auth_choice,settings,updated_by)
VALUES ('McpCatalogTest','docs','shared',1,repeat('b',64),'docs','{}','fixture-admin');
INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
VALUES ('McpCatalogTest','docs','shared','credential',1,'test-key',decode(repeat('00',24),'hex'),
decode(repeat('ab',16),'hex'));
INSERT INTO mcp_tool_catalog_approvals (
    id,team_id,generation,plugin_id,connection_id,install_revision,bundle_digest,setup_revision,
    settings_revision,credential_revision,settings_instance,credential_instance,
    endpoint,fingerprint,tool_count,read_count,key_id,snapshot,actor
)
SELECT '11111111-1111-4111-8111-111111111111',i.team_id,1,i.plugin_id,s.connection_id,
       i.revision,i.digest,s.schema_revision,s.revision,c.revision,extract(epoch FROM s.updated_at)::text,
       encode(sha256(convert_to(jsonb_build_array(jsonb_build_array(c.field_name,c.key_id,encode(c.nonce,'hex')))::text,'UTF8')),'hex'),
       'https://mcp.example.test','cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',
       2,1,'test-key',decode(repeat('ab',50),'hex'),'fixture-admin'
FROM plugin_installations i JOIN plugin_settings s USING(team_id,plugin_id)
JOIN plugin_credentials c USING(team_id,plugin_id,connection_id)
WHERE i.team_id='McpCatalogTest';


INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
VALUES ('McpCatalogTest',1,'C1','one',true,3,'mentions','{}');
INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
VALUES ('McpCatalogTest',1,'C1','1.0',3);
INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,
operation,resource,capabilities,connection_revision,approved)
VALUES ('McpCatalogTest',1,'C1',3,'docs','shared','read','{}','{docs}',1,true);
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
 model_revision,model,tools,org,project,project_id,environment)
VALUES ('00000000-0000-0000-0000-000000000001','McpCatalogTest',1,'C1','1.0',3,'U1','1.0','Old',1,
0,'example/model',true,'','','','');
INSERT INTO mcp_catalog_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor)
VALUES ('10000000-0000-0000-0000-000000000001','McpCatalogTest',1,'C1',3,
 '11111111-1111-4111-8111-111111111111','fixture-admin');
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
 model_revision,model,tools,org,project,project_id,environment)
VALUES ('00000000-0000-0000-0000-000000000002','McpCatalogTest',1,'C1','1.0',3,'U1','2.0','New',2,
0,'example/model',true,'','','','');
INSERT INTO mcp_catalog_delivery_reads(run_id,opt_in_id)
VALUES ('00000000-0000-0000-0000-000000000002','10000000-0000-0000-0000-000000000001');
DO $$
BEGIN
    ASSERT NOT EXISTS(SELECT FROM mcp_catalog_run_reads WHERE run_id='00000000-0000-0000-0000-000000000001');
    ASSERT EXISTS(SELECT FROM mcp_catalog_run_reads WHERE run_id='00000000-0000-0000-0000-000000000002');
    UPDATE channel_grants SET approved=false WHERE team_id='McpCatalogTest' AND plugin_id='docs';
    ASSERT NOT EXISTS(SELECT FROM channel_grants WHERE team_id='McpCatalogTest' AND plugin_id='docs' AND approved);
    ASSERT EXISTS(SELECT FROM mcp_catalog_run_reads WHERE run_id='00000000-0000-0000-0000-000000000002');
    UPDATE plugin_installations SET revision=2 WHERE team_id='McpCatalogTest';
    ASSERT NOT EXISTS(
        SELECT FROM mcp_catalog_run_reads p JOIN mcp_catalog_channel_reads o ON p.opt_in_id=o.id
        JOIN mcp_tool_catalog_approvals_current() a ON a.id=o.approval_id
        WHERE p.run_id='00000000-0000-0000-0000-000000000002');
    DELETE FROM mcp_tool_catalog_approvals WHERE id='11111111-1111-4111-8111-111111111111';
    ASSERT NOT EXISTS(SELECT FROM mcp_catalog_run_reads);
    ASSERT NOT EXISTS(SELECT FROM mcp_catalog_channel_reads);
    ASSERT EXISTS(SELECT FROM mcp_catalog_delivery_reads
        WHERE run_id='00000000-0000-0000-0000-000000000002');
END $$;
ROLLBACK;
