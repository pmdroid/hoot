BEGIN;
ALTER TABLE workspace DROP COLUMN review_model_override;
DELETE FROM _sqlx_migrations WHERE version = 81;
COMMIT;
