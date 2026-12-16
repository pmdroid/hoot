-- Only pending, approved one-shot prompts live here. Delivery uses the regular outbox.
CREATE TABLE thread_wakes (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    actor text NOT NULL,
    cutoff bigint NOT NULL,
    access_scope jsonb NOT NULL,
    due_at timestamptz NOT NULL,
    sealed bytea NOT NULL,
    FOREIGN KEY (team_id,generation,channel,root,scope_revision)
        REFERENCES queue_threads ON DELETE CASCADE
);
CREATE INDEX thread_wakes_due ON thread_wakes(team_id,generation,due_at);
ALTER TABLE queue_runs ADD COLUMN scheduled boolean NOT NULL DEFAULT false;
