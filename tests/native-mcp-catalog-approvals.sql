-- Disposable database only, all native settings/OAuth/approval migrations applied.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('NativeCatalogFixture',1,false),('OtherCatalogFixture',1,true);
INSERT INTO native_mcp_connections(team_id,generation,id,revision,display_name,endpoint,auth,key_id,nonce,ciphertext)
VALUES ('NativeCatalogFixture',1,'11111111-1111-4111-8111-111111111111',1,'Headers fixture',
        'https://mcp.example.com/mcp','{"kind":"headers","names":["authorization"]}',
        'test-key',decode(repeat('12',24),'hex'),decode(repeat('ab',40),'hex')),
       ('OtherCatalogFixture',1,'11111111-1111-4111-8111-111111111111',1,'Other workspace',
        'https://mcp.example.com/mcp','{"kind":"none"}',NULL,NULL,NULL),
       ('NativeCatalogFixture',1,'44444444-4444-4444-8444-444444444444',2,'OAuth fixture',
        'https://mcp.example.com/mcp','{"kind":"oauth_app","app_id":"66666666-6666-4666-8666-666666666666"}',NULL,NULL,NULL);
INSERT INTO native_mcp_oauth_apps(team_id,generation,id,revision,display_name,resource,specification)
VALUES ('NativeCatalogFixture',1,'66666666-6666-4666-8666-666666666666',1,'fixture','https://mcp.example.com/mcp','{}');
INSERT INTO native_mcp_oauth_grants(team_id,generation,connection_id,connection_revision,app_id,app_revision,actor,expires_at,key_id,nonce,ciphertext)
VALUES ('NativeCatalogFixture',1,'44444444-4444-4444-8444-444444444444',2,
        '66666666-6666-4666-8666-666666666666',1,'fixture-admin',now()+interval '1 hour',
        'test-key',decode(repeat('12',24),'hex'),decode(repeat('ab',40),'hex'));

-- Receipt data is synthetic; app tests separately cover plan/approval sealing.
INSERT INTO native_mcp_catalog_approvals (
    id,team_id,generation,connection_id,revision,endpoint,credential_instance,fingerprint,
    tool_count,read_count,actor,key_id,snapshot,preview_actor
)
SELECT CASE c.revision WHEN 1 THEN '22222222-2222-4222-8222-222222222222'
                       ELSE '55555555-5555-4555-8555-555555555555' END::uuid,
       c.team_id,c.generation,c.id,c.revision,c.endpoint,c.credential_instance,repeat('a',64),
       2,1,'fixture-admin','test-key',decode(repeat('ab',50),'hex'),coalesce(c.oauth_actor,'')
FROM native_mcp_catalog_current_connections c WHERE c.team_id='NativeCatalogFixture';

DO $checks$
BEGIN
    ASSERT (SELECT count(*)=2 FROM native_mcp_catalog_current_approvals WHERE team_id='NativeCatalogFixture');
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE team_id='OtherCatalogFixture');
    ASSERT NOT EXISTS (SELECT FROM channel_grants WHERE team_id='NativeCatalogFixture');

    -- Retaining the same connection UUID and revision is not enough to
    -- resurrect reviewed metadata after credential or endpoint drift.
    UPDATE native_mcp_connections SET nonce=decode(repeat('13',24),'hex')
    WHERE team_id='NativeCatalogFixture' AND revision=1;
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE
        team_id='NativeCatalogFixture' AND revision=1);
    UPDATE native_mcp_connections SET nonce=decode(repeat('12',24),'hex'),
        endpoint='https://mcp.example.com/different'
    WHERE team_id='NativeCatalogFixture' AND revision=1;
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE
        team_id='NativeCatalogFixture' AND revision=1);
    UPDATE native_mcp_connections SET endpoint='https://mcp.example.com/mcp'
    WHERE team_id='NativeCatalogFixture' AND revision=1;

    -- Actor identity, OAuth client/grant generation and expiry must be live.
    UPDATE native_mcp_oauth_grants SET actor='other-admin' WHERE team_id='NativeCatalogFixture';
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE oauth_actor='other-admin');
    UPDATE native_mcp_oauth_grants SET actor='fixture-admin',expires_at=now()-interval '1 second'
    WHERE team_id='NativeCatalogFixture';
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE
        team_id='NativeCatalogFixture' AND revision=2);
    UPDATE native_mcp_oauth_grants SET expires_at=now()+interval '1 hour'
    WHERE team_id='NativeCatalogFixture';

    -- Revoke exact approval; a stale ID or another workspace cannot revoke it.
    DELETE FROM native_mcp_catalog_approvals WHERE team_id='OtherCatalogFixture'
      AND generation=1 AND id='22222222-2222-4222-8222-222222222222';
    ASSERT NOT FOUND;
    ASSERT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE
        team_id='NativeCatalogFixture' AND revision=1);
    DELETE FROM native_mcp_catalog_approvals WHERE team_id='NativeCatalogFixture'
      AND generation=1 AND id='22222222-2222-4222-8222-222222222222';
    ASSERT FOUND;
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_current_approvals WHERE
        team_id='NativeCatalogFixture' AND revision=1);
    -- Workspace reinstallation purges all old connection/grant/approval
    -- receipts by foreign key cascade from the old native connection.
    UPDATE workspace SET generation=2 WHERE team_id='NativeCatalogFixture';
    ASSERT NOT EXISTS (SELECT FROM native_mcp_catalog_approvals WHERE team_id='NativeCatalogFixture');
END;
$checks$;
ROLLBACK;
