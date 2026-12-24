-- Hoot saves a memory change a person asks for in Slack directly. There is no
-- approved draft any more.
ALTER TABLE public.memory_changes DROP CONSTRAINT memory_changes_source_check;
UPDATE public.memory_changes SET source='slack' WHERE source='approved_draft';
ALTER TABLE public.memory_changes ADD CONSTRAINT memory_changes_source_check
    CHECK (source IN ('dashboard','slack'));
