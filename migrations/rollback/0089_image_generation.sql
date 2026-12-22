DROP TABLE image_generations;
ALTER TABLE visual_artifacts DROP COLUMN kind;
ALTER TABLE workspace DROP COLUMN image_model;
ALTER TABLE channel_settings
    DROP COLUMN image_generation_revision,
    DROP COLUMN image_generation;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 89;
    END IF;
END $$;
