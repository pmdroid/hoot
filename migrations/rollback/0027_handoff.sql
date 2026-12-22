DROP TABLE handoff_destinations, handoff_selections;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 27;
    END IF;
END $$;
