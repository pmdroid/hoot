-- A deployment has one workspace. Connection and resource approvals remain
-- authoritative in channel_grants. Retain tombstones to prevent ABA and
-- accidental reseeding, and retain every archived release for rollback.
CREATE TABLE plugin_versions (
    team_id text NOT NULL REFERENCES workspace,
    plugin_id text NOT NULL CHECK (plugin_id ~ '^[a-z][a-z0-9_]{0,47}$'),
    digest text NOT NULL,
    payload bytea NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 2097152),
    publisher text NOT NULL CHECK (length(publisher) BETWEEN 1 AND 128),
    release text NOT NULL,
    source text NOT NULL CHECK (source IN ('embedded','archive')),
    reviewed boolean NOT NULL,
    approval jsonb NOT NULL,
    PRIMARY KEY (team_id,plugin_id,digest),
    UNIQUE (team_id,plugin_id,release),
    CHECK (digest = encode(sha256(payload),'hex'))
);

CREATE TABLE plugin_installations (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    epoch bigint NOT NULL CHECK (epoch BETWEEN 1 AND revision),
    state text NOT NULL CHECK (state IN ('enabled','disabled','removed')),
    PRIMARY KEY (team_id,plugin_id),
    FOREIGN KEY (team_id,plugin_id,digest) REFERENCES plugin_versions
);

CREATE TABLE plugin_history (
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    revision bigint NOT NULL,
    digest text NOT NULL,
    actor text NOT NULL,
    action text NOT NULL,
    reviewed boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (team_id,plugin_id,revision),
    FOREIGN KEY (team_id,plugin_id,digest) REFERENCES plugin_versions
);

CREATE FUNCTION hoot_immutable_plugin() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'immutable plugin record';
END $$;
CREATE TRIGGER immutable_release BEFORE UPDATE OR DELETE ON plugin_versions
    FOR EACH ROW EXECUTE FUNCTION hoot_immutable_plugin();
CREATE TRIGGER immutable_history BEFORE UPDATE OR DELETE ON plugin_history
    FOR EACH ROW EXECUTE FUNCTION hoot_immutable_plugin();

CREATE TABLE plugin_pins (
    run_id uuid NOT NULL REFERENCES queue_runs(id) ON DELETE CASCADE,
    team_id text NOT NULL,
    plugin_id text NOT NULL,
    digest text NOT NULL,
    epoch bigint NOT NULL,
    revision bigint NOT NULL,
    PRIMARY KEY (run_id,plugin_id),
    FOREIGN KEY (team_id,plugin_id,digest) REFERENCES plugin_versions
);

CREATE FUNCTION hoot_pin_plugins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.watch_parent IS NULL THEN
        INSERT INTO plugin_pins
        SELECT NEW.id,team_id,plugin_id,digest,epoch,revision FROM plugin_installations
        WHERE team_id=NEW.team_id AND state='enabled'
          AND NEW.grants @> jsonb_build_array(jsonb_build_object('plugin',plugin_id));
    ELSE
        INSERT INTO plugin_pins
        SELECT NEW.id,team_id,plugin_id,digest,epoch,revision FROM plugin_pins
        WHERE run_id=NEW.watch_parent AND team_id=NEW.team_id;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER pin_plugins AFTER INSERT ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION hoot_pin_plugins();
