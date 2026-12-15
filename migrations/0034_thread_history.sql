-- Save the original deadline before repairing locally extended queue rows.
ALTER TABLE queue_runs ADD COLUMN legacy_history_until timestamptz;
UPDATE queue_runs SET legacy_history_until=expires_at
 WHERE stage='sent' AND expires_at>now();

CREATE FUNCTION hoot_bound_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.expires_at := least(NEW.expires_at, NEW.received_at + interval '24 hours');
    RETURN NEW;
END $$;
CREATE TRIGGER bound_run BEFORE INSERT OR UPDATE OF received_at,expires_at ON queue_runs
    FOR EACH ROW EXECUTE FUNCTION hoot_bound_run();
UPDATE queue_runs SET expires_at=received_at + interval '24 hours'
 WHERE expires_at>received_at + interval '24 hours';

-- Keep the existing confirmation sequence even after the last job is gone.
ALTER TABLE queue_threads
    ADD COLUMN forgotten_through bigint NOT NULL DEFAULT 0,
    ADD COLUMN history_version uuid UNIQUE NOT NULL DEFAULT gen_random_uuid(),
    ADD COLUMN checkpoint bytea CHECK (octet_length(checkpoint)<=16424),
    ADD COLUMN checkpoint_format integer,
    ADD COLUMN checkpoint_seq bigint,
    ADD COLUMN checkpoint_scope jsonb,
    ADD COLUMN checkpoint_until timestamptz;

CREATE TABLE thread_turns (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    root text NOT NULL,
    scope_revision bigint NOT NULL,
    seq bigint NOT NULL,
    run_id uuid NOT NULL UNIQUE,
    ts text NOT NULL,
    access_scope jsonb NOT NULL,
    received_at timestamptz NOT NULL,
    expires_at timestamptz,
    legacy boolean NOT NULL,
    sealed bytea NOT NULL CHECK (octet_length(sealed) BETWEEN 40 AND 524288),
    PRIMARY KEY (team_id,generation,channel,root,scope_revision,seq),
    UNIQUE (team_id,generation,channel,root,scope_revision,ts),
    FOREIGN KEY (team_id,generation,channel,root,scope_revision) REFERENCES queue_threads
);
CREATE INDEX thread_boundary ON thread_turns
    (team_id,generation,channel,root,scope_revision,expires_at);
CREATE INDEX thread_expiration ON thread_turns(team_id,expires_at);

-- Losing any evidence invalidates both a published checkpoint and every
-- outstanding publisher, even when the thread subsequently fills up again.
CREATE FUNCTION hoot_invalidate_history() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE queue_threads SET history_version=gen_random_uuid(), checkpoint=NULL,
        checkpoint_format=NULL, checkpoint_seq=NULL, checkpoint_scope=NULL, checkpoint_until=NULL
    WHERE (team_id,generation,channel,root,scope_revision)=
          (OLD.team_id,OLD.generation,OLD.channel,OLD.root,OLD.scope_revision);
    RETURN OLD;
END $$;
CREATE TRIGGER invalidate_history AFTER DELETE OR UPDATE OF expires_at ON thread_turns
    FOR EACH ROW EXECUTE FUNCTION hoot_invalidate_history();

-- A late restriction on a still-present source must also remove the copy
-- and invalidate summaries immediately, before the next cleanup pass.
CREATE FUNCTION hoot_restrict_turn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM thread_turns WHERE run_id=NEW.id;
    RETURN NEW;
END $$;
CREATE TRIGGER restrict_turn AFTER UPDATE OF recalled,admitted,proposal,edit_of,watch_parent,stage
    ON queue_runs FOR EACH ROW WHEN (OLD.stage='sent' AND
      (NEW.recalled<>'[]' OR NOT NEW.admitted OR NEW.proposal IS NOT NULL OR
       NEW.edit_of IS NOT NULL OR NEW.watch_parent IS NOT NULL OR NEW.stage<>'sent'))
    EXECUTE FUNCTION hoot_restrict_turn();
