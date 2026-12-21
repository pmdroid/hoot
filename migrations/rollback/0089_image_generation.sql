DROP TABLE image_generations;
ALTER TABLE visual_artifacts DROP COLUMN kind;
ALTER TABLE workspace DROP COLUMN image_model;
ALTER TABLE channel_settings
    DROP COLUMN image_generation_revision,
    DROP COLUMN image_generation;
