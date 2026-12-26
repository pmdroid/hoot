-- A host-local disk can outlive many VM leases. Keeping the attachment on
-- sandbox_vms makes a failed stop protect the disk until reconciliation.
CREATE TABLE public.sandbox_volumes (
    id uuid PRIMARY KEY,
    host text NOT NULL,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    history_version uuid NOT NULL,
    scope_revision bigint NOT NULL,
    sandbox_revision bigint NOT NULL,
    mode text NOT NULL CHECK (mode = 'scratch'),
    image_digest text NOT NULL,
    reserved_bytes bigint NOT NULL CHECK (reserved_bytes > 0),
    state text NOT NULL CHECK (state IN ('creating','ready','deleting')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    last_activity timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE UNIQUE INDEX sandbox_volumes_thread
    ON public.sandbox_volumes (team_id, generation, channel, root, mode)
    WHERE state <> 'deleting';
CREATE INDEX sandbox_volumes_host ON public.sandbox_volumes (host, last_activity);
ALTER TABLE public.sandbox_vms ADD COLUMN volume_id uuid,
    ADD COLUMN volume_opened boolean NOT NULL DEFAULT false;
CREATE UNIQUE INDEX sandbox_vms_one_writer ON public.sandbox_vms (volume_id)
    WHERE volume_id IS NOT NULL AND state <> 'stopped';

-- A forget, scope change or disable invalidates reuse even before cleanup.
CREATE VIEW public.sandbox_current_volumes WITH (security_invoker = true) AS
    SELECT v.* FROM public.sandbox_volumes v
    JOIN public.workspace w USING (team_id, generation)
    JOIN public.channel_settings c ON
        (c.team_id,c.generation,c.channel,c.scope_revision,c.sandbox_revision) =
        (v.team_id,v.generation,v.channel,v.scope_revision,v.sandbox_revision)
    JOIN public.queue_threads t ON
        (t.team_id,t.generation,t.channel,t.root,t.scope_revision,t.history_version) =
        (v.team_id,v.generation,v.channel,v.root,v.scope_revision,v.history_version)
    WHERE w.active AND c.active AND c.sandbox AND v.state <> 'deleting'
        AND v.created_at > clock_timestamp() - interval '24 hours';
