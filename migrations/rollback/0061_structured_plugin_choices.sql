-- The old worker cannot interpret these payloads.
UPDATE queue_runs SET stage='cancelled',token=NULL,lease_until=NULL
  WHERE mcp_options IS NOT NULL;
CREATE OR REPLACE FUNCTION clear_mcp_pause() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.mcp_ticket := NULL;
  NEW.mcp_sealed := NULL;
  NEW.mcp_until := NULL;
  NEW.mcp_choice := NULL;
  RETURN NEW;
END $$;
ALTER TABLE queue_runs DROP CONSTRAINT mcp_choice_shape,
  DROP COLUMN mcp_options, DROP COLUMN mcp_selected, DROP COLUMN mcp_message_ts, DROP COLUMN mcp_delivery_channel;
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 61;
    END IF;
END $$;
