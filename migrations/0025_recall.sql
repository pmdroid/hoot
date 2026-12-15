ALTER TABLE queue_runs ADD COLUMN recalled jsonb NOT NULL DEFAULT '[]';
