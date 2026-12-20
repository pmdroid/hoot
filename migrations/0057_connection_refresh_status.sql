ALTER TABLE connection_credentials
    ADD COLUMN needs_reconnect boolean NOT NULL DEFAULT false;
