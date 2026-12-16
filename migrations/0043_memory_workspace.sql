-- Workspace memory is an explicit admin opt-in. Reinstalls reset it.
ALTER TABLE workspace ADD COLUMN workspace_memory boolean NOT NULL DEFAULT false;
