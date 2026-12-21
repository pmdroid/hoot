-- Independent opt-in: a normal read grant does not expose a tool catalog.
CREATE TABLE mcp_catalog_channel_reads (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    scope_revision bigint NOT NULL,
    approval_id uuid NOT NULL REFERENCES mcp_tool_catalog_approvals ON DELETE CASCADE,
    actor text NOT NULL,
    UNIQUE(team_id,generation,channel,approval_id),
    FOREIGN KEY(team_id,generation,channel) REFERENCES channel_settings ON DELETE CASCADE
);

-- No backfill: turns admitted before the opt-in cannot acquire it later.
CREATE TABLE mcp_catalog_run_reads (
    run_id uuid NOT NULL REFERENCES queue_runs ON DELETE CASCADE,
    opt_in_id uuid NOT NULL REFERENCES mcp_catalog_channel_reads ON DELETE CASCADE,
    PRIMARY KEY(run_id,opt_in_id)
);
CREATE FUNCTION hoot_pin_mcp_catalog_reads() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO mcp_catalog_run_reads(run_id,opt_in_id)
    SELECT NEW.id,o.id FROM mcp_catalog_channel_reads o
    WHERE o.team_id=NEW.team_id AND o.generation=NEW.generation
      AND o.channel=NEW.channel AND o.scope_revision=NEW.scope_revision;
    RETURN NEW;
END
$$;
CREATE TRIGGER pin_mcp_catalog_reads AFTER INSERT ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION hoot_pin_mcp_catalog_reads();

-- Keep receipts even when opt-in rows are revoked. Pending delivery can
-- then distinguish no catalog read from a revoked catalog dependency.
CREATE TABLE mcp_catalog_delivery_reads (
    run_id uuid NOT NULL REFERENCES queue_runs ON DELETE CASCADE,
    opt_in_id uuid NOT NULL,
    PRIMARY KEY(run_id,opt_in_id)
);
