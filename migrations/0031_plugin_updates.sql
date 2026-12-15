CREATE TABLE plugin_provenance (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    evidence jsonb NOT NULL,
    PRIMARY KEY (team_id,plugin_id,digest),
    FOREIGN KEY (team_id,plugin_id,digest) REFERENCES plugin_versions DEFERRABLE INITIALLY DEFERRED
);
CREATE TRIGGER immutable_provenance BEFORE UPDATE OR DELETE ON plugin_provenance
    FOR EACH ROW EXECUTE FUNCTION hoot_immutable_plugin();

CREATE TABLE plugin_checks (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    publisher text NOT NULL,
    generation bigint NOT NULL,
    revision bigint NOT NULL,
    token uuid,
    due timestamptz NOT NULL,
    failures integer NOT NULL DEFAULT 0,
    candidate bytea CHECK(octet_length(candidate)<=2097152),
    evidence jsonb,
    PRIMARY KEY(team_id,plugin_id,publisher),
    FOREIGN KEY(team_id,plugin_id) REFERENCES plugin_installations
);

CREATE TABLE plugin_notices (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    publisher text NOT NULL,
    release text NOT NULL,
    digest text NOT NULL,
    PRIMARY KEY(team_id,plugin_id,publisher,release,digest),
    FOREIGN KEY(team_id,plugin_id,publisher) REFERENCES plugin_checks
);
