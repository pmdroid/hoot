DO $$ BEGIN
    IF EXISTS (SELECT FROM queue_plans) THEN
        RAISE EXCEPTION 'Drain plans before rollback';
    END IF;
END $$;
DROP TABLE slack_thread_status;
DROP TABLE queue_plans;
