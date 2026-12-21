-- The published archive and its local destination binding are different
-- identities. Every effective artifact remains immutable and pinned by digest.
CREATE FUNCTION public.hoot_archive_source_digest(
    publisher text, digest text, evidence jsonb
) RETURNS text
LANGUAGE sql IMMUTABLE SET search_path=pg_catalog,pg_temp AS $source$
    SELECT CASE
        WHEN publisher='Local archive'
          AND evidence=jsonb_build_object('templateDigest', evidence->>'templateDigest')
          AND evidence->>'templateDigest' ~ '^[0-9a-f]{64}$'
        THEN evidence->>'templateDigest'
        ELSE digest
    END
$source$;

CREATE TABLE public.plugin_release_sources (
    team_id text NOT NULL REFERENCES public.workspace,
    plugin_id text NOT NULL,
    release text NOT NULL,
    publisher text NOT NULL,
    source_digest text NOT NULL CHECK (source_digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (team_id,plugin_id,release),
    UNIQUE (team_id,plugin_id,release,publisher,source_digest)
);
CREATE TRIGGER immutable_plugin_release_source
    BEFORE UPDATE OR DELETE ON public.plugin_release_sources
    FOR EACH ROW EXECUTE FUNCTION public.hoot_immutable_plugin();

ALTER TABLE public.plugin_versions ADD COLUMN release_source_digest text;
-- Only this new column is populated. The existing effective artifacts and
-- review/history records are never rewritten. Run the migration as one txn.
ALTER TABLE public.plugin_versions DISABLE TRIGGER immutable_release;
UPDATE public.plugin_versions AS v
SET release_source_digest=public.hoot_archive_source_digest(
    v.publisher,v.digest,
    (SELECT p.evidence FROM public.plugin_provenance p
     WHERE (p.team_id,p.plugin_id,p.digest)=(v.team_id,v.plugin_id,v.digest))
);
ALTER TABLE public.plugin_versions ENABLE TRIGGER immutable_release;
ALTER TABLE public.plugin_versions ALTER COLUMN release_source_digest SET NOT NULL;

INSERT INTO public.plugin_release_sources(team_id,plugin_id,release,publisher,source_digest)
SELECT team_id,plugin_id,release,publisher,release_source_digest FROM public.plugin_versions;
ALTER TABLE public.plugin_versions
    DROP CONSTRAINT plugin_versions_team_id_plugin_id_release_key,
    ADD CONSTRAINT plugin_versions_source_identity
        FOREIGN KEY (team_id,plugin_id,release,publisher,release_source_digest)
        REFERENCES public.plugin_release_sources(team_id,plugin_id,release,publisher,source_digest);
CREATE INDEX plugin_versions_release_lookup ON public.plugin_versions(team_id,plugin_id,release);

CREATE FUNCTION public.hoot_pin_plugin_release_source() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $pin$
BEGIN
    -- The dashboard stores host-generated binding evidence first; the
    -- provenance FK is deferred. CLI/plain archives have no template proof.
    NEW.release_source_digest := public.hoot_archive_source_digest(
        NEW.publisher,NEW.digest,
        (SELECT p.evidence FROM public.plugin_provenance p
         WHERE (p.team_id,p.plugin_id,p.digest)=(NEW.team_id,NEW.plugin_id,NEW.digest))
    );
    INSERT INTO public.plugin_release_sources(team_id,plugin_id,release,publisher,source_digest)
    VALUES (NEW.team_id,NEW.plugin_id,NEW.release,NEW.publisher,NEW.release_source_digest)
    ON CONFLICT (team_id,plugin_id,release) DO NOTHING;
    IF NOT EXISTS (
        SELECT FROM public.plugin_release_sources r
        WHERE (r.team_id,r.plugin_id,r.release,r.publisher,r.source_digest)
            = (NEW.team_id,NEW.plugin_id,NEW.release,NEW.publisher,NEW.release_source_digest)
    ) THEN
        RAISE unique_violation USING
            MESSAGE='immutable plugin release source',
            CONSTRAINT='plugin_release_source_immutable';
    END IF;
    RETURN NEW;
END
$pin$;
REVOKE ALL ON FUNCTION public.hoot_pin_plugin_release_source() FROM PUBLIC;
CREATE TRIGGER pin_plugin_release_source BEFORE INSERT ON public.plugin_versions
    FOR EACH ROW EXECUTE FUNCTION public.hoot_pin_plugin_release_source();
