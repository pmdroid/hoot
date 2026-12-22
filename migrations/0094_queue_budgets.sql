-- Admission budgets count the runs a person or a channel still has open.
-- Only runs charged at admission carry the mark, so approved wakes, watches,
-- edits, Stop receipts and approval clicks never use up anyone's budget.
-- Fair claiming prefers the channel and person served least recently.
ALTER TABLE queue_runs
    ADD COLUMN budgeted boolean NOT NULL DEFAULT false,
    ADD COLUMN claimed_at timestamptz;
CREATE INDEX queue_claimed ON queue_runs (team_id, generation, claimed_at)
    WHERE claimed_at IS NOT NULL;

-- A refused event keeps its retry identifiers like every other event. The
-- reason feeds the dashboard queue view. The requester and the notice mark
-- bound how often one person is told about a refusal.
ALTER TABLE queue_inbox
    ADD COLUMN refusal text CHECK (refusal IN ('actor_budget', 'channel_budget')),
    ADD COLUMN refused_actor text,
    ADD COLUMN noticed boolean NOT NULL DEFAULT false,
    ADD CHECK ((refusal IS NULL) = (refused_actor IS NULL)),
    ADD CHECK (refusal IS NOT NULL OR NOT noticed);
CREATE INDEX queue_inbox_refusals ON queue_inbox (team_id, generation, received_at)
    WHERE refusal IS NOT NULL;
