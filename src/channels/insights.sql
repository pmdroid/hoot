-- Use the same UTC days as channel_costs. Count distinct participants across
-- each entire window. Adding daily or per-channel counts would double count.
WITH runs AS MATERIALIZED (
    SELECT m.channel, m.recorded_at, m.background, m.delivered,
           $3::date - (m.recorded_at AT TIME ZONE 'UTC')::date AS age,
           m.sample->>'participant' AS person,
           (m.sample->>'response_ms')::bigint AS response_ms,
           (m.sample->>'agent_ok')::boolean AS succeeded,
           m.sample->'actions' AS actions
    FROM recall_metrics m JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
    WHERE m.team_id=$1 AND m.generation=$2 AND m.channel LIKE 'C%'
      AND m.recorded_at >= (($3::date-59)::timestamp AT TIME ZONE 'UTC')
      AND m.recorded_at <= now() AND m.sample->>'agent_ok' IS NOT NULL
), periods(n) AS (VALUES (1),(7),(30)),
counts AS (
    SELECT n, channel,
        count(DISTINCT person) FILTER (WHERE age<n) AS users,
        count(DISTINCT person) FILTER (WHERE age>=n) AS previous,
        count(*) FILTER (WHERE age<n) AS runs,
        count(*) FILTER (WHERE age<n AND succeeded AND delivered) AS successes,
        round(avg(response_ms) FILTER (WHERE age<n AND delivered)) AS average_ms,
        max(recorded_at) FILTER (WHERE age<n) AS last
    FROM runs JOIN periods ON age<2*n WHERE NOT background AND person IS NOT NULL
    GROUP BY GROUPING SETS ((n),(n,channel))
), daily AS (
    SELECT age, count(DISTINCT person) AS users FROM runs
    WHERE age<30 AND NOT background GROUP BY age
), apps AS (
    SELECT n, action->>'app' AS app, count(*) AS calls,
        count(*) FILTER (WHERE action->>'outcome' IN ('unavailable','error','uncertain','rejected')) AS errors,
        max(recorded_at) AS last
    FROM runs JOIN periods ON age<n
    CROSS JOIN LATERAL jsonb_array_elements(actions) AS action
    GROUP BY n, action->>'app'
)
SELECT jsonb_build_object(
    'since',(SELECT min(recorded_at) FROM runs),
    'daily',(SELECT jsonb_object_agg(age,users) FROM daily),
    'periods',(SELECT jsonb_object_agg(n,jsonb_build_object(
        'total',(SELECT to_jsonb(c)-'channel'-'n' FROM counts c WHERE c.n=p.n AND channel IS NULL),
        'channels',coalesce((SELECT jsonb_object_agg(channel,to_jsonb(c)-'channel'-'n')
            FROM counts c WHERE c.n=p.n AND channel IS NOT NULL),'{}'),
        'apps',coalesce((SELECT jsonb_object_agg(a.app,
                (to_jsonb(a)-'app'-'n') || jsonb_build_object('display',c.display_name))
            FROM apps a LEFT JOIN native_mcp_connections c
                ON c.team_id=$1 AND c.generation=$2 AND 'mcp:'||c.id::text=a.app
            WHERE a.n=p.n),'{}')
    )) FROM periods p)
)
