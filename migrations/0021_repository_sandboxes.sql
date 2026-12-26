-- The selected connection and policy outlive a chat VM for delivery checks.
-- A repository VM always receives a fresh disk, never a saved scratch volume.
ALTER TABLE public.sandbox_runs
    DROP CONSTRAINT sandbox_runs_mode_check,
    ADD COLUMN repository_target jsonb,
    ADD CONSTRAINT sandbox_runs_mode_check CHECK (
        (mode = 'scratch' AND repository_target IS NULL) OR
        (mode = 'repository' AND repository_target IS NOT NULL AND jsonb_typeof(repository_target) = 'object')
    );

ALTER TABLE public.sandbox_vms
    DROP CONSTRAINT sandbox_vms_mode_check,
    ADD CONSTRAINT sandbox_vms_mode_check CHECK (
        mode = 'scratch' OR (mode = 'repository' AND volume_id IS NULL)
    );
