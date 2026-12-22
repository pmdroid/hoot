DO $$ BEGIN
    IF EXISTS (SELECT FROM queue_plans) THEN
        RAISE EXCEPTION 'Drain plans before rollback';
    END IF;
END $$;
DROP TABLE slack_thread_status;
DROP TABLE queue_plans;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 48;
    END IF;
END $$;
