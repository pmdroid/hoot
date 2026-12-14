-- Retain only identifiers and policy codes. The audit must outlive the short
-- conversation retention window without keeping any message or reply text.
ALTER TABLE audit_log
    ADD COLUMN run_id uuid,
    ADD COLUMN scope_revision bigint,
    ADD COLUMN operation text,
    ADD COLUMN reason text;
