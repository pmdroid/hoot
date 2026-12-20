-- Local-only provenance for a future verified Linear handoff. No public endpoint
-- writes this table. No credential, issue content, or Slack identifier goes to Paws.
CREATE TABLE linear_paws_notification_origins (
    team_id text NOT NULL REFERENCES workspace,
    generation bigint NOT NULL,
    subscription text NOT NULL,
    workspace_id text NOT NULL,
    project_id text NOT NULL,
    issue_id uuid NOT NULL,
    scope_tag char(64) NOT NULL,
    actor text NOT NULL,
    channel text NOT NULL,
    thread_ts text NOT NULL CHECK (thread_ts ~ '^[0-9]{1,16}\.[0-9]{6}$'),
    scope_revision bigint NOT NULL,
    connection_id text NOT NULL,
    connection_revision bigint NOT NULL,
    plugin_revision bigint NOT NULL,
    grant_resource jsonb NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '90 days',
    PRIMARY KEY(team_id,generation,subscription,workspace_id,project_id,issue_id)
);
ALTER TABLE paws_notification_events DROP CONSTRAINT paws_notification_events_kind_check;
ALTER TABLE paws_notification_events ADD CONSTRAINT paws_notification_events_kind_check
    CHECK (kind IN ('pull_request.ready','question.opened','question.answered'));
ALTER TABLE paws_notification_events ADD COLUMN question_id text;
ALTER TABLE paws_notification_events ADD CONSTRAINT paws_notification_answer_id_required
    CHECK (kind <> 'question.answered' OR question_id IS NOT NULL);
CREATE INDEX paws_notification_answered ON paws_notification_events
    (team_id,generation,subscription,issue_id,scope_tag,question_id) WHERE kind='question.answered';
