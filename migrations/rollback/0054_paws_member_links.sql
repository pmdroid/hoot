DROP TABLE paws_member_grants;
DROP TABLE paws_link_attempts;
ALTER TABLE dashboard_login DROP COLUMN paws_ticket;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 54;
    END IF;
END $$;
