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
CREATE ROLE hoot_catalog_worker NOLOGIN;
GRANT USAGE ON SCHEMA public TO hoot_catalog_worker;
GRANT SELECT,INSERT,UPDATE ON queue_runs TO hoot_catalog_worker;
GRANT SELECT,INSERT ON plugin_pins TO hoot_catalog_worker;
GRANT SELECT ON channel_workspace,plugin_installations TO hoot_catalog_worker;
SET LOCAL ROLE hoot_catalog_worker;
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
 model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES ('00000000-0000-0000-0000-000000000002','McpCatalogTest',1,'C1','1.0',3,'U1','2.0','New',2,
0,'example/model',true,'','','','','50000000-0000-0000-0000-000000000002',now()+interval '5 minutes');
DO $worker$
DECLARE
    run_id constant uuid := '00000000-0000-0000-0000-000000000002';
    lease_token constant uuid := '50000000-0000-0000-0000-000000000002';
    pin_id constant uuid := '10000000-0000-0000-0000-000000000001';
BEGIN
    ASSERT current_user='hoot_catalog_worker';
    ASSERT NOT has_table_privilege(current_user,'public.mcp_catalog_run_reads','SELECT');
    ASSERT NOT has_table_privilege(current_user,'public.mcp_catalog_delivery_reads','INSERT');
    ASSERT NOT has_table_privilege(current_user,'public.mcp_tool_catalog_approvals','SELECT');
    ASSERT NOT has_function_privilege(current_user,'public.hoot_pin_mcp_catalog_reads()','EXECUTE');
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_pins(run_id,NULL,'read',pin_id));
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_pins(run_id,lease_token,'send',NULL));
    ASSERT (SELECT snapshot IS NULL FROM public.hoot_mcp_catalog_run_pins(run_id,lease_token,'read',NULL));
    ASSERT (SELECT snapshot IS NOT NULL FROM public.hoot_mcp_catalog_run_pins(run_id,lease_token,'read',pin_id));
    ASSERT public.hoot_mcp_catalog_delivery_reads(run_id,lease_token,'read')='{}'::uuid[];
    ASSERT NOT public.hoot_record_mcp_catalog_read(run_id,NULL,pin_id);
    ASSERT public.hoot_record_mcp_catalog_read(run_id,lease_token,pin_id);
    ASSERT public.hoot_record_mcp_catalog_read(run_id,lease_token,pin_id);
    ASSERT public.hoot_mcp_catalog_delivery_reads(run_id,lease_token,'read')=ARRAY[pin_id];
    UPDATE queue_runs r SET stage='send',answer='fixture' WHERE r.id=run_id;
    ASSERT NOT public.hoot_record_mcp_catalog_read(run_id,lease_token,pin_id);
    ASSERT (SELECT snapshot IS NULL FROM public.hoot_mcp_catalog_run_pins(run_id,lease_token,'send',pin_id));
    ASSERT public.hoot_mcp_catalog_delivery_reads(run_id,lease_token,'send')=ARRAY[pin_id];
    UPDATE queue_runs r SET lease_until=now()-interval '5 minutes' WHERE r.id=run_id;
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_pins(run_id,lease_token,'send',pin_id));
    ASSERT public.hoot_mcp_catalog_delivery_reads(run_id,lease_token,'send') IS NULL;
END
$worker$;
RESET ROLE;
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
