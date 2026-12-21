-- Apply the documented hoot_app grants before running this fixture.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('NATIVE_PREVIEW_ACTORS',1,true);
INSERT INTO dashboard_session(id,actor,team_id,team_name,generation) VALUES
  ('preview-a','U1','NATIVE_PREVIEW_ACTORS','Fixture',1),
  ('preview-b','U2','NATIVE_PREVIEW_ACTORS','Fixture',1);
SET LOCAL ROLE hoot_app;

INSERT INTO native_mcp_oauth_apps(team_id,generation,id,revision,display_name,resource,specification)
VALUES ('NATIVE_PREVIEW_ACTORS',1,'00000000-0000-4000-8000-000000000001',1,
        'Synthetic issuer','https://mcp.example.test/tools','{}');
INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth)
VALUES ('NATIVE_PREVIEW_ACTORS',1,'00000000-0000-4000-8000-000000000002',1,
        'Synthetic MCP','https://mcp.example.test/tools',
        '{"kind":"oauth_app","app_id":"00000000-0000-4000-8000-000000000001"}');

INSERT INTO native_mcp_oauth_pending(team_id,generation,connection_id,connection_revision,
    app_id,app_revision,actor,session_id,state_digest,key_id,nonce,ciphertext)
SELECT 'NATIVE_PREVIEW_ACTORS',1,'00000000-0000-4000-8000-000000000002',1,
       '00000000-0000-4000-8000-000000000001',1,actor,session_id,repeat(code,43),
       'synthetic',decode(repeat('11',24),'hex'),decode(repeat('22',40),'hex')
FROM (VALUES ('U1','preview-a','A'),('U2','preview-b','B')) t(actor,session_id,code);
INSERT INTO native_mcp_oauth_grants(team_id,generation,connection_id,connection_revision,
    app_id,app_revision,actor,expires_at,key_id,nonce,ciphertext)
SELECT team_id,generation,connection_id,connection_revision,app_id,app_revision,actor,
       clock_timestamp()+interval '5 minutes',key_id,nonce,ciphertext
FROM native_mcp_oauth_pending WHERE team_id='NATIVE_PREVIEW_ACTORS';
INSERT INTO native_mcp_catalog_approvals(id,team_id,generation,connection_id,revision,endpoint,
    credential_instance,fingerprint,tool_count,read_count,actor,key_id,snapshot,preview_actor)
SELECT CASE WHEN oauth_actor='U1' THEN '00000000-0000-4000-8000-000000000003'::uuid
            ELSE '00000000-0000-4000-8000-000000000004'::uuid END,
       team_id,generation,id,revision,endpoint,credential_instance,repeat('a',64),1,1,
       oauth_actor,'synthetic',decode(repeat('22',40),'hex'),oauth_actor
FROM native_mcp_catalog_current_connections WHERE team_id='NATIVE_PREVIEW_ACTORS';
INSERT INTO native_mcp_discovery_status(team_id,generation,connection_id,revision,endpoint,
    credential_instance,network_revision,tool_count,preview_actor)
SELECT c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,w.network_revision,1,c.oauth_actor
FROM native_mcp_catalog_current_connections c JOIN workspace w USING(team_id,generation)
WHERE c.team_id='NATIVE_PREVIEW_ACTORS'
ON CONFLICT(team_id,generation,connection_id,preview_actor) DO UPDATE SET tool_count=EXCLUDED.tool_count;

DO $check$
BEGIN
    IF current_user <> 'hoot_app' OR EXISTS (
        SELECT FROM pg_roles WHERE rolname=current_user AND rolsuper
    ) THEN
        RAISE EXCEPTION 'fixture must run as the documented restricted role';
    END IF;
    IF (SELECT count(*) FROM native_mcp_catalog_current_approvals WHERE team_id='NATIVE_PREVIEW_ACTORS') <> 2
        OR (SELECT count(*) FROM native_mcp_discovery_status WHERE team_id='NATIVE_PREVIEW_ACTORS') <> 2 THEN
        RAISE EXCEPTION 'each actor needs a separate preview';
    END IF;
    UPDATE native_mcp_oauth_pending SET claimed=true
    WHERE team_id='NATIVE_PREVIEW_ACTORS' AND actor='U1' AND session_id='preview-b';
    IF FOUND THEN RAISE EXCEPTION 'different browser cannot claim the pending record'; END IF;
    UPDATE native_mcp_oauth_pending SET claimed=true
    WHERE team_id='NATIVE_PREVIEW_ACTORS' AND actor='U1' AND session_id='preview-a' AND NOT claimed;
    IF NOT FOUND THEN RAISE EXCEPTION 'first claim failed'; END IF;
    UPDATE native_mcp_oauth_pending SET claimed=true
    WHERE team_id='NATIVE_PREVIEW_ACTORS' AND actor='U1' AND session_id='preview-a' AND NOT claimed;
    IF FOUND THEN RAISE EXCEPTION 'duplicate claim accepted'; END IF;
    DELETE FROM native_mcp_oauth_grants WHERE team_id='NATIVE_PREVIEW_ACTORS' AND actor='U1';
    IF EXISTS (SELECT FROM native_mcp_catalog_current_approvals
               WHERE team_id='NATIVE_PREVIEW_ACTORS' AND oauth_actor='U1')
       OR NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals
                      WHERE team_id='NATIVE_PREVIEW_ACTORS' AND oauth_actor='U2')
       OR NOT EXISTS (SELECT FROM native_mcp_oauth_pending
                      WHERE team_id='NATIVE_PREVIEW_ACTORS' AND actor='U2' AND NOT claimed) THEN
        RAISE EXCEPTION 'actor A removal affected the actor B consent or preview';
    END IF;
END;
$check$;

ROLLBACK;
