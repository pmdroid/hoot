DROP TABLE network_policy_audit;
DROP TABLE channel_network_rules;
DROP TABLE workspace_network_rules;
ALTER TABLE channel_settings DROP COLUMN network_revision;
ALTER TABLE workspace DROP COLUMN network_revision;
