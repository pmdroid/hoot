DO $$
BEGIN
    IF EXISTS (SELECT FROM queue_runs WHERE slack_parts IS NOT NULL) THEN
        RAISE EXCEPTION 'Drain multipart Slack deliveries before rollback';
    END IF;
END $$;
ALTER TABLE queue_runs DROP COLUMN slack_parts, DROP COLUMN part_id, DROP COLUMN part_receipts;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 29;
    END IF;
END $$;
