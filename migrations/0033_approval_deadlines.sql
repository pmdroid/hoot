CREATE INDEX queue_approval_due ON queue_runs(team_id, generation, proposal_until, id)
    WHERE stage='sent' AND consumed_at IS NULL AND proposal IS NOT NULL;
CREATE INDEX queue_approval_interrupted ON queue_runs(team_id, generation, lease_until)
    WHERE stage='read' AND edit_version=1;
