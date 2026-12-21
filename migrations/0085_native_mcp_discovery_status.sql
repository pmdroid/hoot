-- A successful list is metadata, never a channel grant or execution receipt.
CREATE TABLE native_mcp_discovery_status (
    team_id text NOT NULL,
    generation bigint NOT NULL,
    connection_id uuid NOT NULL,
    revision bigint NOT NULL,
    endpoint text NOT NULL,
    credential_instance text NOT NULL CHECK (credential_instance ~ '^[0-9a-f]{64}$'),
    network_revision bigint NOT NULL,
    tool_count integer CHECK (tool_count BETWEEN 0 AND 512),
    PRIMARY KEY (team_id, generation, connection_id),
    FOREIGN KEY (team_id,generation,connection_id) REFERENCES native_mcp_connections ON DELETE CASCADE
);
-- NULL tool_count means the latest attempt failed. No schemas, names or provider errors are stored.
