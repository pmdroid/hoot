-- What the owning host last measured for a VM that is not stopped, for the
-- admin page. Any Hoot process can serve the page, so it lives here. A sample
-- that stopped arriving tells the page that the host no longer reports.
ALTER TABLE public.sandbox_vms
    ADD COLUMN stats jsonb,
    ADD COLUMN stats_at timestamp with time zone;
