-- Expanding from one project to the installation's full visibility requires
-- fresh channel approval. Invalidate in-flight runs and any old OAuth form.
ALTER TABLE workspace RENAME COLUMN linear_project TO linear_scope;
UPDATE workspace SET linear_scope='workspace', active=false,
    revision=revision+1, scope_revision=scope_revision+1
WHERE linear_scope <> '';
ALTER TABLE workspace ADD CONSTRAINT linear_scope_values CHECK (linear_scope IN ('','workspace'));
UPDATE dashboard_session SET linear_authorization=NULL WHERE linear_authorization IS NOT NULL;
