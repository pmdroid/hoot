ALTER TABLE workspace DROP COLUMN review_model_override;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 81;
    END IF;
END $$;
