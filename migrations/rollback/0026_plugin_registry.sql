DROP TRIGGER pin_plugins ON queue_runs;
DROP FUNCTION hoot_pin_plugins();
DROP TABLE plugin_pins, plugin_history, plugin_installations, plugin_versions;
DROP FUNCTION hoot_immutable_plugin();
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 26;
    END IF;
END $$;
