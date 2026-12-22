DROP INDEX paws_notification_answered;
DELETE FROM paws_notification_events WHERE kind='question.answered';
ALTER TABLE paws_notification_events DROP CONSTRAINT paws_notification_answer_id_required;
ALTER TABLE paws_notification_events DROP COLUMN question_id;
ALTER TABLE paws_notification_events DROP CONSTRAINT paws_notification_events_kind_check;
ALTER TABLE paws_notification_events ADD CONSTRAINT paws_notification_events_kind_check
    CHECK (kind IN ('pull_request.ready','question.opened'));
DROP TABLE linear_paws_notification_origins;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 58;
    END IF;
END $$;
