-- One disposable VM per row. A VM belongs to one run, the token that run held
-- when it started, one host, one thread and one mode. The row outlives the VM
-- and the run, so a restarted host can find what it must reap, and so a
-- replacement can see whether the old guest is proven gone.
CREATE TABLE public.sandbox_vms (
    vm_id uuid PRIMARY KEY,
    run_id uuid NOT NULL,
    token uuid NOT NULL,
    host text NOT NULL CHECK (host <> ''),
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    mode text NOT NULL CHECK (mode = 'scratch'),
    state text NOT NULL CHECK (state IN ('starting', 'running', 'stopping', 'stopped')),
    started_at timestamp with time zone NOT NULL DEFAULT clock_timestamp(),
    stopped_at timestamp with time zone,
    CHECK ((state = 'stopped') = (stopped_at IS NOT NULL))
);

-- One writer per thread: at most one VM per thread is not yet proven stopped.
-- A replacement waits until the supervisor has proven the old guest gone.
CREATE UNIQUE INDEX sandbox_vms_one_per_thread
    ON public.sandbox_vms (team_id, generation, channel, root)
    WHERE state <> 'stopped';

CREATE INDEX sandbox_vms_held ON public.sandbox_vms (host) WHERE state <> 'stopped';

-- Every operation is recorded before it is dispatched to the guest. A sealed
-- result is only ever delivered again. A dispatched operation whose outcome is
-- uncertain becomes interrupted and is never dispatched again. Commands are
-- not stored; the result is guest output the caller has already bounded.
CREATE TABLE public.sandbox_operations (
    op_id uuid PRIMARY KEY,
    vm_id uuid NOT NULL REFERENCES public.sandbox_vms(vm_id) ON DELETE CASCADE,
    run_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('exec', 'edit', 'poll')),
    state text NOT NULL CHECK (state IN ('dispatched', 'sealed', 'interrupted')),
    result jsonb,
    dispatched_at timestamp with time zone NOT NULL DEFAULT clock_timestamp(),
    finished_at timestamp with time zone,
    CHECK ((state = 'sealed') = (result IS NOT NULL)),
    CHECK ((state = 'dispatched') = (finished_at IS NULL))
);

CREATE INDEX sandbox_operations_dispatched
    ON public.sandbox_operations (vm_id) WHERE state = 'dispatched';
