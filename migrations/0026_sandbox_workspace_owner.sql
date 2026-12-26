-- Existing explicitly shared workspaces have no individual owner.
ALTER TABLE public.sandbox_volumes ADD COLUMN owner_actor text
    CHECK (owner_actor IS NULL OR owner_actor <> '');
DROP INDEX public.sandbox_volumes_thread;
CREATE UNIQUE INDEX sandbox_volumes_thread
    ON public.sandbox_volumes (team_id, generation, channel, root, mode, COALESCE(owner_actor, ''))
    WHERE state <> 'deleting';
