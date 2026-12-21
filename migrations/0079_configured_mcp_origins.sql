-- Settings use this projection to list destinations for explicit egress policy
-- edits. It returns origins, not endpoint paths, credentials, or tool grants.
CREATE FUNCTION public.hoot_configured_mcp_origins(target_team text, target_generation bigint)
RETURNS TABLE(origin text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $origins$
    SELECT DISTINCT 'https://' || split_part(c.endpoint, '/', 3)
    FROM public.native_mcp_connections c
    JOIN public.workspace w USING (team_id, generation)
    WHERE c.team_id = target_team AND c.generation = target_generation AND w.active
      AND c.endpoint LIKE 'https://%'
      AND split_part(c.endpoint, '/', 3) ~ '^[a-z0-9][a-z0-9.-]*[a-z0-9]$'
$origins$;
