-- The existing queue lease and channel snapshot own the paused request.
ALTER TABLE queue_runs
  ADD COLUMN mcp_ticket uuid,
  ADD COLUMN mcp_sealed bytea,
  ADD COLUMN mcp_until timestamptz,
  ADD COLUMN mcp_choice text CHECK (mcp_choice IN ('resume', 'cancel'));
CREATE UNIQUE INDEX mcp_ticket_once ON queue_runs(mcp_ticket) WHERE mcp_ticket IS NOT NULL;

CREATE FUNCTION clear_mcp_pause() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.mcp_ticket := NULL;
  NEW.mcp_sealed := NULL;
  NEW.mcp_until := NULL;
  NEW.mcp_choice := NULL;
  RETURN NEW;
END $$;
CREATE TRIGGER clear_mcp_pause BEFORE UPDATE OF stage ON queue_runs
  FOR EACH ROW WHEN (OLD.mcp_ticket IS NOT NULL AND NEW.stage <> 'read')
  EXECUTE FUNCTION clear_mcp_pause();
