-- One numeric observation per queue run. The random thread epoch allows erasure
-- without copying a Slack message timestamp or requester into telemetry.
CREATE TABLE recall_metrics (
    run_id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL CHECK (channel NOT LIKE 'D%'),
    scope_revision bigint NOT NULL,
    epoch uuid NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    background boolean NOT NULL,
    delivered boolean NOT NULL DEFAULT false,
    sample jsonb NOT NULL
);
CREATE INDEX recall_recent ON recall_metrics(team_id,generation,recorded_at);
CREATE INDEX recall_forget ON recall_metrics(epoch);
CREATE INDEX turns_for_recall ON thread_turns(team_id,generation,channel,scope_revision,received_at DESC);
