-- Disposable PostgreSQL. A queue writer has no direct native credential access.
BEGIN;
SET LOCAL plpgsql.check_asserts='on';
INSERT INTO workspace(team_id,generation,active) VALUES ('NativeRunFixture',1,true);
INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
VALUES ('NativeRunFixture',1,'C1','Native',true,1,'mentions'),('NativeRunFixture',1,'C2','Other',true,2,'mentions');
INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth,key_id,nonce,ciphertext)
VALUES ('NativeRunFixture',1,'11111111-1111-4111-8111-111111111111',1,'test',
 'https://mcp.example.org/mcp','{"kind":"headers","names":["authorization"]}',
 'test-key',decode(repeat('12',24),'hex'),decode(repeat('ab',40),'hex'));
INSERT INTO native_mcp_catalog_approvals(id,team_id,generation,connection_id,revision,endpoint,credential_instance,fingerprint,tool_count,read_count,actor,key_id,snapshot)
SELECT '22222222-2222-4222-8222-222222222222',team_id,generation,id,revision,endpoint,credential_instance,
 repeat('a',64),2,1,'fixture-admin','test-key',decode(repeat('ab',50),'hex')
FROM native_mcp_catalog_current_connections WHERE team_id='NativeRunFixture';
INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
VALUES ('NativeRunFixture',1,'C1','1.000','1'),('NativeRunFixture',1,'C2','2.000','2');
-- Approval alone offers nothing. A later grant must not widen this run.
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES ('33333333-3333-4333-8333-333333333330','NativeRunFixture',1,'C1','1.000',1,'U1','1.000','synthetic',0,0,'fixture',true,'','','','',
 '44444444-4444-4444-8444-444444444444',now()+interval '5 minutes');

INSERT INTO native_mcp_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor)
VALUES ('55555555-5555-4555-8555-555555555555','NativeRunFixture',1,'C1',1,
 '22222222-2222-4222-8222-222222222222','fixture-admin');

CREATE ROLE fixture_native_queue;
GRANT INSERT ON queue_runs TO fixture_native_queue;
-- Mirror the existing queue admission and plugin pinning trigger privileges.
-- Do not add direct privileges on any native MCP relation.
GRANT SELECT ON channel_workspace, plugin_installations TO fixture_native_queue;
GRANT SELECT, INSERT ON plugin_pins TO fixture_native_queue;
-- The owner-rights read functions are callable only by roles granted them
-- by name once migration 0090 is applied, as the runtime role is in the
-- documented grant block. CI also runs this file on a schema at 0078.
GRANT EXECUTE ON FUNCTION public.hoot_native_mcp_live_read(uuid,uuid,text,uuid,boolean),
 public.hoot_native_mcp_record_read(uuid,uuid,uuid), public.hoot_native_mcp_delivery_read(uuid,uuid) TO fixture_native_queue;
SET LOCAL ROLE fixture_native_queue;
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES
 ('33333333-3333-4333-8333-333333333333','NativeRunFixture',1,'C1','1.000',1,'U1','1.001','synthetic',0,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444444',now()+interval '5 minutes'),
 ('33333333-3333-4333-8333-333333333334','NativeRunFixture',1,'C2','2.000',2,'U1','2.000','synthetic',0,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444444',now()+interval '5 minutes');
DO $verify$
BEGIN
    ASSERT NOT has_table_privilege(current_user,'native_mcp_connections','SELECT');
    ASSERT NOT has_table_privilege(current_user,'native_mcp_run_reads','INSERT');
    ASSERT NOT has_table_privilege(current_user,'native_mcp_catalog_approvals','SELECT');
    ASSERT NOT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333330','44444444-4444-4444-8444-444444444444','read',NULL,false));
    ASSERT NOT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333334','44444444-4444-4444-8444-444444444444','read',NULL,false));
    ASSERT NOT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444445','read',NULL,false));
    ASSERT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444','read',NULL,true)
                  WHERE read_count=1 AND credential_ciphertext IS NULL);
    ASSERT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444','read','55555555-5555-4555-8555-555555555555',true)
                  WHERE credential_ciphertext IS NOT NULL);
    ASSERT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555555');
END;
$verify$;
RESET ROLE;
UPDATE queue_runs SET stage='send',answer='synthetic' WHERE id='33333333-3333-4333-8333-333333333333';
SET LOCAL ROLE fixture_native_queue;
DO $verify$
BEGIN
    ASSERT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444','send','55555555-5555-4555-8555-555555555555',true)
                  WHERE credential_ciphertext IS NULL AND snapshot IS NULL);
    ASSERT cardinality(hoot_native_mcp_delivery_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444'))=1;
END;
$verify$;
RESET ROLE;
DELETE FROM native_mcp_catalog_approvals WHERE id='22222222-2222-4222-8222-222222222222';
SET LOCAL ROLE fixture_native_queue;
DO $verify$
BEGIN
    ASSERT NOT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444','send','55555555-5555-4555-8555-555555555555',true));
    ASSERT cardinality(hoot_native_mcp_delivery_read('33333333-3333-4333-8333-333333333333','44444444-4444-4444-8444-444444444444'))=1;
END;
$verify$;
ROLLBACK;
