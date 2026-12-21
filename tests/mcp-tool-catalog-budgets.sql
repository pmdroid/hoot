-- Run against a disposable database with all migrations applied.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('McpBudgetTest',1,true);
CREATE TEMP TABLE budget_fixture(n integer PRIMARY KEY, approval uuid, pin uuid,
    plugin text, read_count integer, size_bytes integer);
INSERT INTO budget_fixture
SELECT i,gen_random_uuid(),gen_random_uuid(),'budget_' || i,
    CASE i WHEN 1 THEN 33 WHEN 2 THEN 512 WHEN 3 THEN 300
           WHEN 4 THEN 212 WHEN 5 THEN 213 ELSE 1 END,
    CASE WHEN i BETWEEN 6 AND 9 THEN 550000 ELSE 1 END
FROM generate_series(1,26) i;

INSERT INTO plugin_versions
SELECT 'McpBudgetTest',plugin,encode(sha256('fixture'::bytea),'hex'),
       'fixture'::bytea,'fixture','1','archive',true,'{}' FROM budget_fixture;
INSERT INTO plugin_installations
SELECT team_id,plugin_id,digest,1,1,'enabled' FROM plugin_versions WHERE team_id='McpBudgetTest';
INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,auth_choice,settings,updated_by)
SELECT 'McpBudgetTest',plugin,'shared',1,repeat('b',64),plugin,'{}','fixture-admin' FROM budget_fixture;
INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
SELECT 'McpBudgetTest',plugin,'shared','credential',1,'test-key',decode(repeat('00',24),'hex'),
       decode(repeat('ab',16),'hex') FROM budget_fixture;

INSERT INTO mcp_tool_catalog_approvals (
    id,team_id,generation,plugin_id,connection_id,install_revision,bundle_digest,setup_revision,
    settings_revision,credential_revision,settings_instance,credential_instance,
    endpoint,fingerprint,tool_count,read_count,key_id,snapshot,actor
)
SELECT b.approval,i.team_id,1,i.plugin_id,s.connection_id,
       i.revision,i.digest,s.schema_revision,s.revision,c.revision,extract(epoch FROM s.updated_at)::text,
       encode(sha256(convert_to(jsonb_build_array(jsonb_build_array(c.field_name,c.key_id,encode(c.nonce,'hex')))::text,'UTF8')),'hex'),
       'https://mcp.example.test',repeat('c',64),b.read_count,b.read_count,'test-key',
       decode(repeat('ab',b.size_bytes),'hex'),'fixture-admin'
FROM budget_fixture b JOIN plugin_installations i ON i.plugin_id=b.plugin AND i.team_id='McpBudgetTest'
JOIN plugin_settings s USING(team_id,plugin_id)
JOIN plugin_credentials c USING(team_id,plugin_id,connection_id);

INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
SELECT 'McpBudgetTest',1,channel,channel,true,position,'mentions','{}'
FROM unnest(ARRAY['C33','C512','C512SUM','C513SUM','CCONNECTIONS','CBYTES','CRACE']) WITH ORDINALITY AS channels(channel,position);
INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,
operation,resource,capabilities,connection_revision,approved)
SELECT 'McpBudgetTest',1,s.channel,s.scope_revision,b.plugin,'shared','read','{}','{docs}',1,true
FROM budget_fixture b CROSS JOIN channel_settings s WHERE s.team_id='McpBudgetTest';

CREATE FUNCTION pg_temp.enable_fixture(channel text, sample integer) RETURNS boolean
LANGUAGE sql VOLATILE AS $$
  SELECT public.hoot_enable_mcp_catalog('McpBudgetTest',1,channel,approval,gen_random_uuid(),'fixture-admin')
  FROM budget_fixture WHERE n=sample;
$$;
DO $$
BEGIN
    ASSERT pg_temp.enable_fixture('C33',1);
    ASSERT pg_temp.enable_fixture('CRACE',3);
    ASSERT pg_temp.enable_fixture('C512',2);
    ASSERT pg_temp.enable_fixture('C512SUM',3);
    ASSERT pg_temp.enable_fixture('C512SUM',4);
    ASSERT NOT pg_temp.enable_fixture('C512SUM',10);
    ASSERT pg_temp.enable_fixture('C513SUM',3);
    ASSERT NOT pg_temp.enable_fixture('C513SUM',5);
    FOR i IN 10..25 LOOP
        ASSERT pg_temp.enable_fixture('CCONNECTIONS',i);
    END LOOP;
    ASSERT NOT pg_temp.enable_fixture('CCONNECTIONS',26);
    FOR i IN 6..8 LOOP
        ASSERT pg_temp.enable_fixture('CBYTES',i);
    END LOOP;
    ASSERT NOT pg_temp.enable_fixture('CBYTES',9);
END $$;

INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
VALUES ('McpBudgetTest',1,'C512SUM','1.0',3);
CREATE ROLE hoot_catalog_budget_worker NOLOGIN;
GRANT USAGE ON SCHEMA public TO hoot_catalog_budget_worker;
GRANT SELECT,INSERT,UPDATE ON queue_runs TO hoot_catalog_budget_worker;
GRANT SELECT,INSERT ON plugin_pins TO hoot_catalog_budget_worker;
GRANT SELECT ON channel_workspace,plugin_installations TO hoot_catalog_budget_worker;
SET LOCAL ROLE hoot_catalog_budget_worker;
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
 model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES ('60000000-0000-0000-0000-000000000001','McpBudgetTest',1,'C512SUM','1.0',3,'U1','1.0','New',1,
0,'example/model',true,'','','','','60000000-0000-0000-0000-000000000002',now()+interval '5 minutes');
DO $$
DECLARE
    turn_id constant uuid := '60000000-0000-0000-0000-000000000001';
    lease_token constant uuid := '60000000-0000-0000-0000-000000000002';
    selected uuid;
BEGIN
    ASSERT current_user='hoot_catalog_budget_worker';
    ASSERT NOT has_table_privilege(current_user,'public.mcp_catalog_run_reads','SELECT');
    ASSERT NOT has_table_privilege(current_user,'public.mcp_tool_catalog_approvals','SELECT');
    ASSERT (SELECT count(*)=2 AND sum(read_count)=512 AND bool_and(snapshot IS NULL)
            FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'read',NULL,true));
    SELECT opt_in INTO selected
        FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'read',NULL,false)
        WHERE read_count=300;
    ASSERT (SELECT count(*)=1 AND bool_and(read_count=300 AND snapshot IS NULL)
            FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'read',selected,false));
    ASSERT (SELECT count(*)=1 AND bool_and(snapshot IS NOT NULL)
            FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'read',selected,true));
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_inventory(turn_id,NULL,'read',selected,true));
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'send',selected,true));
    UPDATE queue_runs SET lease_until=now()-interval '1 minute' WHERE id=turn_id;
    ASSERT NOT EXISTS(SELECT FROM public.hoot_mcp_catalog_run_inventory(turn_id,lease_token,'read',selected,true));
END $$;
RESET ROLE;
ROLLBACK;
