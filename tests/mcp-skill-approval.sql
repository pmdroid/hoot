-- Run only after applying all migrations to a disposable PostgreSQL database.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('McpTest',1,true);
INSERT INTO plugin_versions
  SELECT 'McpTest','docs',encode(sha256('fixture'::bytea),'hex'),'fixture'::bytea,
    'fixture','1','archive',true,'{}';
INSERT INTO plugin_installations
  SELECT team_id,plugin_id,digest,1,1,'enabled' FROM plugin_versions WHERE team_id='McpTest';
INSERT INTO plugin_settings(team_id,plugin_id,connection_id,revision,schema_revision,auth_choice,settings,updated_by)
  VALUES ('McpTest','docs','shared',2,repeat('b',64),'docs','{}','fixture-admin');
INSERT INTO plugin_credentials(team_id,plugin_id,connection_id,field_name,revision,key_id,nonce,ciphertext)
  VALUES ('McpTest','docs','shared','credential',3,'test-key',decode(repeat('00',24),'hex'),decode(repeat('ab',16),'hex'));
INSERT INTO mcp_skill_snapshots
    (id,team_id,generation,plugin_id,install_revision,bundle_digest,setup_revision,
     settings_revision,credential_revision,uri,name,description,sha256,bytes,key_id,markdown,actor,session_id)
  SELECT '11111111-1111-4111-8111-111111111111','McpTest',1,'docs',1,digest,repeat('b',64),
    2,3,'skill://docs/guide/SKILL.md','guide','Synthetic reviewed skill.',repeat('c',64),10,
    'test-key',decode(repeat('ab',50),'hex'),'fixture-admin','session-one'
  FROM plugin_installations WHERE team_id='McpTest';

DO $$
BEGIN
  -- Draft never appears in an approved lookup. Digest and actor are exact.
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  ASSERT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE session_id='session-one' AND sha256=repeat('c',64) AND expires_at>now());
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE session_id='other');
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE sha256=repeat('d',64));
  UPDATE mcp_skill_snapshots SET approved_at=now(), read_tool='docs_lookup', tool_revision='test-schema'
    WHERE team_id='McpTest';
  ASSERT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL AND read_tool='docs_lookup');
  BEGIN
    INSERT INTO mcp_skill_snapshots
      SELECT '22222222-2222-4222-8222-222222222222', team_id,generation,plugin_id,install_revision,bundle_digest,
        setup_revision,settings_revision,credential_revision,uri,name,description,sha256,bytes,key_id,markdown,
        actor,session_id,created_at,expires_at,approved_at,revoked_at,read_tool,tool_revision
      FROM mcp_skill_snapshots WHERE team_id='McpTest';
    RAISE EXCEPTION 'duplicate approval accepted';
  EXCEPTION WHEN unique_violation THEN NULL;
  END;
  UPDATE plugin_credentials SET revision=4 WHERE team_id='McpTest';
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  UPDATE plugin_credentials SET revision=3 WHERE team_id='McpTest';
  UPDATE plugin_installations SET revision=2 WHERE team_id='McpTest';
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  UPDATE plugin_installations SET revision=1 WHERE team_id='McpTest';
  UPDATE workspace SET generation=2 WHERE team_id='McpTest';
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  UPDATE workspace SET generation=1 WHERE team_id='McpTest';
  UPDATE plugin_settings SET revision=3 WHERE team_id='McpTest';
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  UPDATE plugin_settings SET revision=2 WHERE team_id='McpTest';
  UPDATE mcp_skill_snapshots SET revoked_at=now(), markdown=NULL WHERE team_id='McpTest';
  ASSERT NOT EXISTS(SELECT FROM mcp_skill_snapshots_current() WHERE approved_at IS NOT NULL);
  ASSERT EXISTS(SELECT FROM mcp_skill_snapshots WHERE team_id='McpTest' AND markdown IS NULL);
END $$;
ROLLBACK;
