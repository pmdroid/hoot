-- Choices reuse the same queue lease, expiry and encrypted payload as URL
-- elicitation. The Slack callback only selects an index, never a host value.
ALTER TABLE queue_runs
  ADD COLUMN mcp_options smallint CHECK (mcp_options BETWEEN 1 AND 25),
  ADD COLUMN mcp_selected smallint,
  ADD COLUMN mcp_delivery_channel text CHECK (mcp_delivery_channel ~ '^D[A-Z0-9]+$'),
  ADD COLUMN mcp_message_ts text CHECK (mcp_message_ts ~ '^[0-9]{1,16}\.[0-9]{6}$'),
  ADD CONSTRAINT mcp_choice_shape CHECK (
    CASE WHEN mcp_options IS NULL THEN mcp_selected IS NULL AND mcp_message_ts IS NULL AND mcp_delivery_channel IS NULL
      ELSE mcp_ticket IS NOT NULL AND mcp_delivery_channel IS NOT NULL AND
        CASE WHEN mcp_choice='resume' THEN
          mcp_message_ts IS NOT NULL AND mcp_selected IS NOT NULL AND
          mcp_selected >= 0 AND mcp_selected < mcp_options
        ELSE mcp_selected IS NULL END
    END
  );

CREATE OR REPLACE FUNCTION clear_mcp_pause() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.mcp_ticket := NULL;
  NEW.mcp_sealed := NULL;
  NEW.mcp_until := NULL;
  NEW.mcp_choice := NULL;
  NEW.mcp_options := NULL;
  NEW.mcp_selected := NULL;
  NEW.mcp_message_ts := NULL;
  NEW.mcp_delivery_channel := NULL;
  RETURN NEW;
END $$;
