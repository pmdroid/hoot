-- Revert only before a release has more than one destination binding.
-- The restored unique constraint intentionally refuses lossy rollback.
DROP TRIGGER pin_plugin_release_source ON public.plugin_versions;
DROP FUNCTION public.hoot_pin_plugin_release_source();
ALTER TABLE public.plugin_versions
    DROP CONSTRAINT plugin_versions_source_identity,
    DROP COLUMN release_source_digest,
    ADD CONSTRAINT plugin_versions_team_id_plugin_id_release_key
        UNIQUE (team_id,plugin_id,release);
DROP INDEX public.plugin_versions_release_lookup;
DROP TABLE public.plugin_release_sources;
DROP FUNCTION public.hoot_archive_source_digest(text,text,jsonb);
DO $$ BEGIN
    IF to_regclass('_sqlx_migrations') IS NOT NULL THEN
        DELETE FROM _sqlx_migrations WHERE version = 83;
    END IF;
END $$;
