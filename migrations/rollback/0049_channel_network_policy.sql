DROP TABLE network_policy_audit;
DROP TABLE channel_network_rules;
DROP TABLE workspace_network_rules;
ALTER TABLE channel_settings DROP COLUMN network_revision;
ALTER TABLE workspace DROP COLUMN network_revision;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 49;
    END IF;
END $$;
