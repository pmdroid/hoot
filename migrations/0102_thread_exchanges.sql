-- What an attempt read from connected apps, sealed. It waits here until Slack
-- confirms the answer, then moves into the turn in thread_turns.
ALTER TABLE queue_runs ADD COLUMN exchange bytea
    CHECK (octet_length(exchange) BETWEEN 40 AND 131072);
