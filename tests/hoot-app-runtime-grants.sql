-- Run through the documented runtime-grants CI step.
-- The CI connection owns the test database; the statements below do not.
BEGIN;
INSERT INTO workspace(team_id,generation,active) VALUES ('DCR_RUNTIME_TEST',1,true);
-- One audit row past the retention function's 30-day floor and one inside it.
INSERT INTO audit_log(team_id,actor,action,created_at) VALUES
    ('DCR_RUNTIME_TEST','U1','runtime_test',now()-interval '31 days'),
    ('DCR_RUNTIME_TEST','U1','runtime_test',now()-interval '29 days');
SET LOCAL ROLE hoot_app;

-- Include production DCR claim here (expanded by the CI driver).

-- security_invoker views and functions also need access to their base tables.
SELECT count(*) FROM channel_workspace;
SELECT count(*) FROM native_mcp_catalog_current_connections;
SELECT count(*) FROM native_mcp_catalog_current_approvals;
SELECT count(*) FROM mcp_skill_snapshots_current();
SELECT count(*) FROM mcp_tool_catalog_approvals_current();
-- The channel page lists configured MCP destinations through this projection.
SELECT count(*) FROM hoot_configured_mcp_origins('DCR_RUNTIME_TEST',1);

-- These are the exact columns changed when rebinding a staged plugin review.
UPDATE plugin_reviews SET id=id, payload=payload, digest=digest, evidence=evidence WHERE false;
-- The origin insert's idempotency update must be permitted, not a wider update.
INSERT INTO linear_paws_notification_origins(issue_id)
    SELECT NULL::uuid WHERE false
    ON CONFLICT (team_id,generation,subscription,workspace_id,project_id,issue_id)
    DO UPDATE SET issue_id=EXCLUDED.issue_id;

DO $check$
DECLARE
    relation text;
    missing text;
    first_claim uuid;
    duplicate_claim uuid;
BEGIN
    IF current_user <> 'hoot_app'
        OR EXISTS (SELECT FROM pg_roles WHERE rolname=current_user AND rolsuper) THEN
        RAISE EXCEPTION 'runtime grants must be tested as the restricted role';
    END IF;

    -- Inventory the resulting schema, not a hard-coded migration range.
    -- Deliberately inaccessible tables are classified here and checked below.
    SELECT string_agg(c.relname::text, ', ' ORDER BY c.relname)
      INTO missing
      FROM pg_class c
      JOIN pg_namespace n ON n.oid = c.relnamespace
     WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
       AND c.relname::text NOT IN (
           'note_scopes', 'note_files', 'note_operations', 'note_revisions',
           'note_deletions', 'note_maintenance', 'native_mcp_run_reads',
           'native_mcp_delivery_reads', 'plugin_release_sources'
       )
       AND NOT has_table_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,DELETE')
       AND NOT has_any_column_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES');
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'unclassified public tables after migrations: %', missing;
    END IF;

    -- Legacy notes data and the security-definer-owned ledger tables should
    -- remain inaccessible directly to the runtime role.
    FOREACH relation IN ARRAY ARRAY[
        'note_scopes', 'note_files', 'note_operations', 'note_revisions',
        'note_deletions', 'note_maintenance', 'native_mcp_run_reads',
        'native_mcp_delivery_reads', 'plugin_release_sources'
    ] LOOP
        IF has_table_privilege(current_user,relation,
            'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
            OR has_any_column_privilege(current_user,relation,'SELECT,INSERT,UPDATE,REFERENCES') THEN
            RAISE EXCEPTION 'runtime role has direct access to %',relation;
        END IF;
    END LOOP;

    -- Functions that run with the schema owner's rights are granted by name:
    -- none is left callable by every role, and the documented block gives the
    -- runtime role each one it calls. Trigger functions need no grant.
    SELECT string_agg(p.oid::regprocedure::text, ', ' ORDER BY p.oid::regprocedure::text)
      INTO missing
      FROM pg_proc p
      JOIN pg_namespace n ON n.oid = p.pronamespace
     WHERE n.nspname = 'public' AND p.prosecdef
       AND has_function_privilege('public', p.oid, 'EXECUTE');
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'owner-rights functions callable by every role: %', missing;
    END IF;
    SELECT string_agg(p.oid::regprocedure::text, ', ' ORDER BY p.oid::regprocedure::text)
      INTO missing
      FROM pg_proc p
      JOIN pg_namespace n ON n.oid = p.pronamespace
     WHERE n.nspname = 'public' AND p.prosecdef
       AND p.prorettype <> 'pg_catalog.trigger'::regtype
       AND NOT has_function_privilege(current_user, p.oid, 'EXECUTE');
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'owner-rights functions missing from the runtime grants: %', missing;
    END IF;

    IF has_table_privilege(current_user, 'native_mcp_dcr_attempts',
            'UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
        OR has_any_column_privilege(current_user, 'native_mcp_dcr_attempts', 'UPDATE,REFERENCES') THEN
        RAISE EXCEPTION 'runtime role can mutate an existing DCR claim';
    END IF;

    EXECUTE 'EXECUTE hoot_claim_dcr(''DCR_RUNTIME_TEST'',1,''https://mcp.example.test/tools'',''00000000-0000-4000-8000-000000000001'',''https://issuer.example.test/register'',32)'
        INTO first_claim;
    EXECUTE 'EXECUTE hoot_claim_dcr(''DCR_RUNTIME_TEST'',1,''https://mcp.example.test/tools'',''00000000-0000-4000-8000-000000000002'',''https://issuer.example.test/register'',32)'
        INTO duplicate_claim;
    IF first_claim IS DISTINCT FROM '00000000-0000-4000-8000-000000000001'::uuid
        OR duplicate_claim IS NOT NULL THEN
        RAISE EXCEPTION 'only the first DCR attempt may claim the resource';
    END IF;

    IF hoot_native_mcp_record_tool(
        '00000000-0000-4000-8000-000000000001',
        '00000000-0000-4000-8000-000000000002',
        '00000000-0000-4000-8000-000000000003', repeat('f', 64)
    ) IS DISTINCT FROM false OR cardinality(hoot_native_mcp_recent_tools(
        '00000000-0000-4000-8000-000000000001',
        '00000000-0000-4000-8000-000000000002',
        '00000000-0000-4000-8000-000000000003'
    )) IS DISTINCT FROM 0 THEN
        RAISE EXCEPTION 'a missing lease cannot record or retrieve prior tools';
    END IF;

    IF NOT has_column_privilege(current_user,'channel_workspace','scope_revision','UPDATE')
        OR has_column_privilege(current_user,'channel_workspace','channel','UPDATE') THEN
        RAISE EXCEPTION 'the channel workspace row-lock grant has the wrong scope';
    END IF;
    BEGIN
        UPDATE channel_workspace SET scope_revision=scope_revision WHERE false;
        RAISE EXCEPTION 'the channel workspace join view unexpectedly permits updates';
    EXCEPTION WHEN object_not_in_prerequisite_state OR feature_not_supported THEN
        NULL; -- The column privilege is only for the row lock on this join view.
    END;
    -- The audit trail is append-only for the runtime role. Expiry goes through
    -- the host function, which keeps its own minimum age.
    IF has_table_privilege(current_user,'audit_log','SELECT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
        OR has_any_column_privilege(current_user,'audit_log','SELECT,UPDATE,REFERENCES') THEN
        RAISE EXCEPTION 'runtime role can read or change audit rows directly';
    END IF;
    INSERT INTO audit_log(team_id,actor,action) VALUES ('DCR_RUNTIME_TEST','U1','runtime_test');
    IF hoot_expire_audit_log(1,100) IS DISTINCT FROM 1 OR hoot_expire_audit_log(1,100) IS DISTINCT FROM 0 THEN
        RAISE EXCEPTION 'audit expiry must remove only rows older than its 30-day floor';
    END IF;
    IF has_column_privilege(current_user,'linear_paws_notification_origins','actor','UPDATE')
        OR has_column_privilege(current_user,'plugin_reviews','actor','UPDATE') THEN
        RAISE EXCEPTION 'runtime role can change an unrelated review or origin identity';
    END IF;
END
$check$;

-- The live-lease functions remain callable but admit no synthetic missing lease.
SELECT count(*) FROM hoot_native_mcp_live_read(
    '00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002',
    'read',NULL,false
);
SELECT count(*) FROM hoot_native_mcp_live_write(
    '00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002',
    NULL,false
);
SELECT hoot_native_mcp_record_read(
    '00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002',
    '00000000-0000-4000-8000-000000000003'
);
SELECT hoot_native_mcp_delivery_read(
    '00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002'
);

ROLLBACK;
