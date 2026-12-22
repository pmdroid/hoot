-- Disposable PostgreSQL, after every migration. One channel shares two
-- native MCP connections; each grant is pinned, recorded and revoked alone.
BEGIN;
SET LOCAL plpgsql.check_asserts='on';
INSERT INTO workspace(team_id,generation,active) VALUES ('NativeMultiFixture',1,true);
INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
VALUES ('NativeMultiFixture',1,'C1','Native',true,1,'mentions');
INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth,key_id,nonce,ciphertext)
VALUES
 ('NativeMultiFixture',1,'11111111-1111-4111-8111-111111111111',1,'alpha',
  'https://mcp.alpha.example.org/mcp','{"kind":"headers","names":["authorization"]}',
  'test-key',decode(repeat('12',24),'hex'),decode(repeat('ab',40),'hex')),
 ('NativeMultiFixture',1,'11111111-1111-4111-8111-111111111112',1,'beta',
  'https://mcp.beta.example.org/mcp','{"kind":"none"}',NULL,NULL,NULL);
INSERT INTO native_mcp_catalog_approvals(id,team_id,generation,connection_id,revision,endpoint,credential_instance,fingerprint,tool_count,read_count,actor,key_id,snapshot)
SELECT CASE WHEN id='11111111-1111-4111-8111-111111111111'
            THEN '22222222-2222-4222-8222-222222222221'::uuid
            ELSE '22222222-2222-4222-8222-222222222222'::uuid END,
 team_id,generation,id,revision,endpoint,credential_instance,
 repeat('a',64),2,1,'fixture-admin','test-key',decode(repeat('ab',50),'hex')
FROM native_mcp_catalog_current_connections WHERE team_id='NativeMultiFixture';
INSERT INTO native_mcp_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor)
VALUES
 ('55555555-5555-4555-8555-555555555551','NativeMultiFixture',1,'C1',1,'22222222-2222-4222-8222-222222222221','fixture-admin'),
 ('55555555-5555-4555-8555-555555555552','NativeMultiFixture',1,'C1',1,'22222222-2222-4222-8222-222222222222','fixture-admin');
-- A second grant of the same approval (and so of the same connection) is refused.
DO $unique$
BEGIN
    INSERT INTO native_mcp_channel_reads(id,team_id,generation,channel,scope_revision,approval_id,actor)
    VALUES ('55555555-5555-4555-8555-555555555553','NativeMultiFixture',1,'C1',1,'22222222-2222-4222-8222-222222222221','fixture-admin');
    RAISE EXCEPTION 'a connection was shared twice with one channel';
EXCEPTION WHEN unique_violation THEN NULL;
END;
$unique$;
INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
VALUES ('NativeMultiFixture',1,'C1','1.000','1');
INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,token,lease_until)
VALUES ('33333333-3333-4333-8333-333333333331','NativeMultiFixture',1,'C1','1.000',1,'U1','1.001','synthetic',0,0,'fixture',true,'','','','',
 '44444444-4444-4444-8444-444444444444',now()+interval '5 minutes');
DO $verify$
BEGIN
    -- Admission pins every live grant of the channel.
    ASSERT (SELECT count(*) FROM native_mcp_run_reads WHERE run_id='33333333-3333-4333-8333-333333333331')=2;
    ASSERT (SELECT count(*) FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','read',NULL,false))=2;
    -- Credentials only for the one grant asked for.
    ASSERT (SELECT count(*) FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','read',NULL,true)
            WHERE credential_ciphertext IS NOT NULL)=0;
    ASSERT (SELECT count(*) FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','read','55555555-5555-4555-8555-555555555551',true)
            WHERE grant_id='55555555-5555-4555-8555-555555555551' AND credential_ciphertext IS NOT NULL)=1;
    ASSERT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555551');
    ASSERT hoot_native_mcp_record_tool('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555551',repeat('1',64));
    ASSERT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555552');
    -- Recording a grant again keeps its tool hashes.
    ASSERT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555551');
    ASSERT (SELECT tool_hashes FROM native_mcp_delivery_reads WHERE grant_id='55555555-5555-4555-8555-555555555551')=ARRAY[repeat('1',64)];
END;
$verify$;
-- Revoking one grant leaves the other live for the same run.
DELETE FROM native_mcp_channel_reads WHERE id='55555555-5555-4555-8555-555555555551';
DO $verify$
BEGIN
    ASSERT NOT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','read','55555555-5555-4555-8555-555555555551',false));
    ASSERT NOT hoot_native_mcp_record_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555551');
    ASSERT EXISTS(SELECT FROM hoot_native_mcp_live_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444','read','55555555-5555-4555-8555-555555555552',false));
END;
$verify$;
UPDATE queue_runs SET stage='send',answer='synthetic' WHERE id='33333333-3333-4333-8333-333333333331';
DO $verify$
BEGIN
    -- Delivery still sees both receipts, so the revoked one blocks it.
    ASSERT cardinality(hoot_native_mcp_delivery_read('33333333-3333-4333-8333-333333333331','44444444-4444-4444-8444-444444444444'))=2;
END;
$verify$;
ROLLBACK;
