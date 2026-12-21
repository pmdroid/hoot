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

DO $$
BEGIN
    ASSERT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest' AND tool_count=2 AND read_count=1);
    UPDATE workspace SET generation=2 WHERE team_id='McpCatalogTest';
    ASSERT NOT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest');
    UPDATE workspace SET generation=1 WHERE team_id='McpCatalogTest';
    UPDATE plugin_installations SET state='disabled' WHERE team_id='McpCatalogTest';
    ASSERT NOT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest');
    UPDATE plugin_installations SET state='enabled' WHERE team_id='McpCatalogTest';
    UPDATE plugin_settings SET updated_at=updated_at+interval '1 second' WHERE team_id='McpCatalogTest';
    ASSERT NOT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest');
    UPDATE plugin_settings SET updated_at=updated_at-interval '1 second' WHERE team_id='McpCatalogTest';
    DELETE FROM plugin_credentials WHERE team_id='McpCatalogTest';
    ASSERT NOT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest');
    INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
    VALUES ('McpCatalogTest','docs','shared','credential',1,'test-key',decode(repeat('01',24),'hex'),
    decode(repeat('ef',16),'hex'));
    -- Reconnect restarts revision numbers; new credential instances cannot revive approval.
    ASSERT NOT EXISTS(SELECT FROM mcp_tool_catalog_approvals_current() WHERE team_id='McpCatalogTest');
END $$;
ROLLBACK;
