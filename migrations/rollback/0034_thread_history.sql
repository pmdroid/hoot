-- Run with workers stopped and psql -1. Never silently lose the only copy
-- or expose a forgotten reply to a worker using the old history query.
DO $$
BEGIN
    IF EXISTS (SELECT FROM thread_turns h WHERE (h.expires_at IS NULL OR h.expires_at>now())
       AND NOT EXISTS (SELECT FROM queue_runs r WHERE r.id=h.run_id AND r.expires_at>=h.expires_at))
       OR EXISTS (SELECT FROM queue_runs WHERE legacy_history_until>expires_at AND legacy_history_until>now())
       OR EXISTS (SELECT FROM queue_threads WHERE checkpoint IS NOT NULL)
       OR EXISTS (SELECT FROM queue_runs r JOIN queue_threads t
          USING(team_id,generation,channel,root,scope_revision)
          WHERE r.cutoff<=t.forgotten_through AND r.expires_at>now()) THEN
        RAISE EXCEPTION 'Drain or explicitly forget retained threads and wait for queue expiry before rollback';
    END IF;
END $$;
DROP TRIGGER restrict_turn ON queue_runs;
DROP FUNCTION hoot_restrict_turn();
DROP TABLE thread_turns;
DROP FUNCTION hoot_invalidate_history();
ALTER TABLE queue_threads DROP COLUMN forgotten_through, DROP COLUMN history_version,
 DROP COLUMN checkpoint, DROP COLUMN checkpoint_format, DROP COLUMN checkpoint_seq,
 DROP COLUMN checkpoint_scope, DROP COLUMN checkpoint_until;
DROP TRIGGER bound_run ON queue_runs;
DROP FUNCTION hoot_bound_run();
ALTER TABLE queue_runs DROP COLUMN legacy_history_until;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 34;
    END IF;
END $$;
