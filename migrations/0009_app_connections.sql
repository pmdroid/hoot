-- Old monitor restrictions must never silently expand an active audience.
ALTER TABLE workspace RENAME COLUMN datadog_monitor TO datadog_site;
UPDATE workspace SET datadog_site=split_part(datadog_site,'/',1),
 active=false, scope_revision=scope_revision+1, revision=revision+1
 WHERE datadog_site <> '';
ALTER TABLE dashboard_session ADD COLUMN linear_authorization jsonb;
ALTER TABLE workspace ADD COLUMN linear_oauth boolean NOT NULL DEFAULT false;
