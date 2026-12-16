DO $$ BEGIN
    IF EXISTS (SELECT FROM thread_wakes) OR EXISTS (
        SELECT FROM queue_runs WHERE scheduled AND stage IN ('read','send','reconcile')
    ) THEN RAISE EXCEPTION 'Drain thread wakes before rollback'; END IF;
END $$;
DROP TABLE thread_wakes;
ALTER TABLE queue_runs DROP COLUMN scheduled;
