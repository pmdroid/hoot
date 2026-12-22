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


INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
VALUES ('NativeRunFixture',1,'C1','2.100',1);
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES
 ('33333333-3333-4333-8333-333333333340','NativeRunFixture',1,'C1','1.000',1,'U1','1.001','synthetic',1,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444440',now()+interval '5 minutes'),
 ('33333333-3333-4333-8333-333333333341','NativeRunFixture',1,'C1','1.000',1,'U1','1.002','synthetic',20,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444441',now()+interval '5 minutes'),
 ('33333333-3333-4333-8333-333333333342','NativeRunFixture',1,'C1','1.000',1,'U2','1.003','synthetic',20,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444442',now()+interval '5 minutes'),
 ('33333333-3333-4333-8333-333333333343','NativeRunFixture',1,'C1','2.100',1,'U1','2.101','synthetic',20,0,'fixture',true,'','','','',
  '44444444-4444-4444-8444-444444444443',now()+interval '5 minutes');

UPDATE queue_runs SET admitted=true WHERE team_id='NativeRunFixture';
CREATE ROLE fixture_native_recent;
DO $acl$ BEGIN
 ASSERT NOT has_function_privilege('fixture_native_recent','public.hoot_native_mcp_recent_tools(uuid,uuid,uuid)','EXECUTE');
 ASSERT NOT has_function_privilege('fixture_native_recent','public.hoot_native_mcp_record_tool(uuid,uuid,uuid,text)','EXECUTE');
 ASSERT NOT has_function_privilege('fixture_native_recent','public.hoot_native_mcp_record_read(uuid,uuid,uuid)','EXECUTE');
END; $acl$;
GRANT EXECUTE ON FUNCTION public.hoot_native_mcp_recent_tools(uuid,uuid,uuid), public.hoot_native_mcp_record_tool(uuid,uuid,uuid,text),
 public.hoot_native_mcp_record_read(uuid,uuid,uuid) TO fixture_native_recent;
SET LOCAL ROLE fixture_native_recent;
DO $checks$ BEGIN
 ASSERT NOT has_table_privilege(current_user,'public.native_mcp_delivery_reads','SELECT');
 ASSERT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333340','44444444-4444-4444-8444-444444444440','55555555-5555-4555-8555-555555555555');
 ASSERT NOT hoot_native_mcp_record_tool('33333333-3333-4333-8333-333333333340','44444444-4444-4444-8444-444444444440','55555555-5555-4555-8555-555555555555','invalid');
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333341','44444444-4444-4444-8444-444444444441','55555555-5555-4555-8555-555555555555'))=0;
 FOR n IN 1..4 LOOP
   ASSERT hoot_native_mcp_record_tool('33333333-3333-4333-8333-333333333340','44444444-4444-4444-8444-444444444440','55555555-5555-4555-8555-555555555555',repeat(n::text,64));
 END LOOP;
END; $checks$;
RESET ROLE;
UPDATE queue_runs SET stage='sent',answer='synthetic',reply_ts='1.004',reply_seq=10,handoff_evidence=true
WHERE id='33333333-3333-4333-8333-333333333340';
INSERT INTO thread_turns(team_id,generation,channel,root,scope_revision,seq,run_id,ts,access_scope,received_at,expires_at,legacy,sealed)
SELECT team_id,generation,channel,root,scope_revision,reply_seq,id,ts,'[]'::jsonb,received_at,expires_at,false,decode(repeat('ab',64),'hex')
FROM queue_runs WHERE id='33333333-3333-4333-8333-333333333340';
SET LOCAL ROLE fixture_native_recent;
DO $checks$ BEGIN
 ASSERT hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333341','44444444-4444-4444-8444-444444444441','55555555-5555-4555-8555-555555555555')
    = ARRAY[repeat('4',64),repeat('3',64),repeat('2',64)];
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333341','44444444-4444-4444-8444-444444444440','55555555-5555-4555-8555-555555555555'))=0;
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333342','44444444-4444-4444-8444-444444444442','55555555-5555-4555-8555-555555555555'))=0;
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333343','44444444-4444-4444-8444-444444444443','55555555-5555-4555-8555-555555555555'))=0;
END; $checks$;
RESET ROLE;
UPDATE queue_threads SET forgotten_through=10 WHERE team_id='NativeRunFixture' AND root='1.000';
SET LOCAL ROLE fixture_native_recent;
DO $forget$ BEGIN
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333341','44444444-4444-4444-8444-444444444441','55555555-5555-4555-8555-555555555555'))=0;
END; $forget$;
RESET ROLE;
UPDATE queue_threads SET forgotten_through=0 WHERE team_id='NativeRunFixture' AND root='1.000';
DELETE FROM native_mcp_catalog_approvals WHERE id='22222222-2222-4222-8222-222222222222';
SET LOCAL ROLE fixture_native_recent;
DO $revoked$ BEGIN
 ASSERT cardinality(hoot_native_mcp_recent_tools('33333333-3333-4333-8333-333333333341','44444444-4444-4444-8444-444444444441','55555555-5555-4555-8555-555555555555'))=0;
END; $revoked$;
ROLLBACK;
