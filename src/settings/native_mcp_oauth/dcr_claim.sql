INSERT INTO native_mcp_dcr_attempts
    (team_id,generation,resource,application_id,registration_endpoint)
 SELECT w.team_id,w.generation,$3,$4,$5 FROM workspace w
 WHERE w.team_id=$1 AND w.generation=$2 AND w.active
   AND NOT EXISTS(SELECT 1 FROM native_mcp_oauth_apps a
     WHERE a.team_id=w.team_id AND a.generation=w.generation AND a.id=$4)
   AND (SELECT count(*) FROM native_mcp_oauth_apps a
     WHERE a.team_id=w.team_id AND a.generation=w.generation)<$6
   AND (SELECT count(*) FROM native_mcp_dcr_attempts d
     WHERE d.team_id=w.team_id AND d.generation=w.generation)<$6
 ON CONFLICT DO NOTHING RETURNING application_id
