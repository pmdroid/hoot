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

-- Hoot refreshes a saved MCP tool list in place and locks it first.
SELECT id FROM native_mcp_catalog_approvals WHERE false FOR UPDATE;
UPDATE native_mcp_catalog_approvals SET checked_at=now(), snapshot=snapshot WHERE false;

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
           'native_mcp_run_reads', 'native_mcp_delivery_reads', 'plugin_release_sources'
       )
       AND NOT has_table_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,DELETE')
       AND NOT has_any_column_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES');
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'unclassified public tables after migrations: %', missing;
    END IF;

    -- The security-definer-owned ledger tables should remain inaccessible
    -- directly to the runtime role.
    FOREACH relation IN ARRAY ARRAY[
        'native_mcp_run_reads', 'native_mcp_delivery_reads', 'plugin_release_sources'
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

-- The sandbox policy reads a run with its channel, workspace and recorded
-- sandbox under a share lock, records an open idempotently and audits it.
SELECT r.id FROM queue_runs r
    LEFT JOIN workspace w ON (w.team_id,w.generation)=(r.team_id,r.generation)
    LEFT JOIN channel_settings c ON (c.team_id,c.generation,c.channel)=(r.team_id,r.generation,r.channel)
    LEFT JOIN sandbox_runs s ON s.run_id=r.id
    WHERE false FOR SHARE OF r;
INSERT INTO sandbox_runs(run_id,team_id,generation,channel,root,actor,mode,scope_revision,sandbox_revision)
    SELECT NULL::uuid,'',0::bigint,'','','','scratch',0::bigint,0::bigint WHERE false
    ON CONFLICT (run_id) DO UPDATE SET run_id=excluded.run_id;
UPDATE channel_settings SET sandbox=sandbox, sandbox_revision=sandbox_revision WHERE false;
INSERT INTO audit_log(team_id,actor,action,operation,reason,sandbox_mode,sandbox_revision)
    VALUES ('DCR_RUNTIME_TEST','U1','access.deny','Sandbox.Open','sandbox_off','scratch',0);

-- A VM claims its thread from the run's lease, records and seals operations
-- fenced on the same lease, and is marked stopped, reaped and pruned.
INSERT INTO sandbox_vms(vm_id,run_id,token,host,team_id,generation,channel,root,mode,state)
    SELECT gen_random_uuid(), r.id, r.token, 'h', r.team_id, r.generation, r.channel, r.root,
        'scratch', 'starting'
    FROM queue_runs r WHERE false ON CONFLICT DO NOTHING;
UPDATE sandbox_vms v SET state='running' FROM queue_runs r WHERE false AND r.id=v.run_id;
INSERT INTO sandbox_operations(op_id,vm_id,run_id,kind,state)
    SELECT gen_random_uuid(), v.vm_id, v.run_id, 'exec', 'dispatched'
    FROM sandbox_vms v JOIN queue_runs r ON r.id=v.run_id WHERE false
    ON CONFLICT (op_id) DO NOTHING;
SELECT run_id, state, result FROM sandbox_operations WHERE false;
INSERT INTO sandbox_publications(proposal_id) SELECT NULL::uuid WHERE false ON CONFLICT DO NOTHING;
UPDATE sandbox_publications SET commit_sha=NULL, pr_number=NULL WHERE false;
SELECT proposal_id, commit_sha, pr_number FROM sandbox_publications WHERE false;
UPDATE sandbox_operations o SET state='sealed', result='{}', finished_at=now()
    FROM sandbox_vms v, queue_runs r WHERE false AND v.vm_id=o.vm_id AND r.id=v.run_id;
UPDATE sandbox_operations SET state='interrupted', finished_at=now() WHERE false;
UPDATE sandbox_vms SET state='stopped', stopped_at=now() WHERE false;
UPDATE sandbox_vms SET stats='{}', stats_at=now() WHERE false;
SELECT vm_id, stats, stats_at FROM sandbox_vms WHERE false;
DELETE FROM sandbox_vms WHERE false;
SELECT id FROM sandbox_current_volumes WHERE false;
SELECT count(*) FROM pr_reviews;
INSERT INTO pr_reviews(run_id) SELECT NULL::uuid WHERE false;
DELETE FROM pr_reviews WHERE false;
INSERT INTO sandbox_results(id) SELECT NULL::uuid WHERE false;
SELECT id FROM sandbox_results WHERE false;
DELETE FROM sandbox_results WHERE false;
INSERT INTO sandbox_volumes(id) SELECT NULL::uuid WHERE false;
UPDATE sandbox_volumes SET state='deleting' WHERE false;
DELETE FROM sandbox_volumes WHERE false;

-- Implementer jobs are admitted, locked, steered and closed by the runtime role.
INSERT INTO implementer_jobs(id,team_id,generation,channel,root,actor,origin,model,task,
        deadline,max_tool_calls,max_spend_micros,model_pin,scope_revision,sandbox_revision)
    VALUES ('00000000-0000-0000-0000-000000004560','DCR_RUNTIME_TEST',1,'C1','1.1','U1','Ev1',
        'model','task',now()+interval '1 hour',1,1,'{"model":"model"}',1,1);
SELECT id FROM implementer_jobs WHERE team_id='DCR_RUNTIME_TEST' FOR UPDATE;
INSERT INTO implementer_directions(job_id,event_id,actor,text)
    VALUES ('00000000-0000-0000-0000-000000004560','Es1','U1','direction');
UPDATE implementer_directions SET state='too_late', settled_at=now()
    WHERE job_id='00000000-0000-0000-0000-000000004560';
UPDATE implementer_jobs SET state='stopped', finished_at=now()
    WHERE id='00000000-0000-0000-0000-000000004560';

ROLLBACK;
