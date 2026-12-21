-- Image generation. Each channel has its own permission, off by default, that
-- a dashboard admin turns on. The workspace has one image model, picked and
-- tested by an admin separately from the chat model. '' means none is picked.
ALTER TABLE channel_settings
    ADD COLUMN image_generation boolean NOT NULL DEFAULT false,
    ADD COLUMN image_generation_revision bigint NOT NULL DEFAULT 0;
ALTER TABLE workspace ADD COLUMN image_model text NOT NULL DEFAULT '';

-- A generated image is stored like a mockup, with a prompt and no HTML.
ALTER TABLE visual_artifacts
    ADD COLUMN kind text NOT NULL DEFAULT 'mockup' CHECK (kind IN ('mockup','image'));

-- One row per paid request to the image provider, for the daily cap per
-- channel. The prompt is never stored here.
CREATE TABLE image_generations (
    id uuid PRIMARY KEY,
    team_id text NOT NULL,
    generation bigint NOT NULL,
    channel text NOT NULL,
    run_id uuid NOT NULL,
    actor text NOT NULL,
    model text NOT NULL,
    -- The provider's listed price for this request, checked against the cap.
    listed_micro_usd bigint NOT NULL CHECK (listed_micro_usd >= 0),
    -- What the provider reported it charged, when it reported one.
    cost_micro_usd bigint CHECK (cost_micro_usd >= 0),
    -- started: sent, no answer recorded. made: an image came back.
    -- refused, failed: the provider said no or failed, and bills nothing.
    -- unknown: no answer in time, so the request may still be billed.
    outcome text NOT NULL DEFAULT 'started'
        CHECK (outcome IN ('started','made','refused','failed','unknown')),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX image_generations_channel
    ON image_generations (team_id, generation, channel, created_at);
