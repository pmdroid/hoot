-- Removes the encrypted note-entry memory that 0052 replaced with one Markdown
-- document per audience. Nothing reads or writes these tables or columns, and
-- the runtime role never had access to them. Their content is deleted for good.
-- memory_vectors exists only where an operator applied the optional semantic
-- memory DDL by hand.
DROP TABLE IF EXISTS memory_vectors;
DROP TABLE note_revisions, note_deletions, note_maintenance,
    note_operations, note_files, note_scopes;
DROP FUNCTION note_files_bump_index();

-- The learning queue flag and the workspace memory opt-in. Dropping
-- learn_pending also drops the queue_learning_ready index.
ALTER TABLE queue_runs DROP COLUMN learn_pending;
ALTER TABLE workspace DROP COLUMN workspace_memory;
