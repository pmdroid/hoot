WITH fence AS (
  SELECT w.team_id
  FROM channel_workspace w
  JOIN channel_grants g USING (team_id,generation,channel,scope_revision)
  JOIN plugin_installations i USING (team_id,plugin_id)
  JOIN connection_credentials c ON c.team_id=w.team_id AND c.provider=g.plugin_id
  JOIN plugin_settings ps ON ps.team_id=w.team_id AND ps.plugin_id=g.plugin_id AND ps.connection_id=g.connection_id
  JOIN personal_plugin_grants p ON
    p.team_id=w.team_id AND p.workspace_generation=w.generation
    AND p.actor=$5 AND p.plugin_id=g.plugin_id AND p.connection_id=g.connection_id
  JOIN paws_webhook_bindings b ON b.team_id=w.team_id AND b.generation=w.generation
  JOIN plugin_installations pi ON pi.team_id=b.team_id AND pi.plugin_id=b.plugin_id
  WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$6 AND w.scope_revision=$8
    AND w.active AND g.approved AND g.plugin_id='linear' AND g.operation='write'
    AND g.connection_id=$9 AND g.connection_revision=$10 AND g.resource=$12
    AND i.state='enabled' AND i.revision=$11 AND c.revision=$10 AND NOT c.needs_reconnect
    AND ps.revision=$22 AND p.connection_revision=$22 AND p.grant_generation=$13 AND p.ciphertext IS NOT NULL
    AND b.id=$14 AND b.plugin_id='paws' AND pi.state='enabled' AND pi.revision=b.plugin_revision
    AND b.subscription=$3 AND b.workspace_id=$4 AND (b.project_id IS NULL OR b.project_id=$15)
    AND b.subscription_revision=$19
  FOR SHARE OF w,g,i,c,ps,p,b,pi
)
INSERT INTO linear_paws_notification_origins
  (team_id,generation,subscription,workspace_id,actor,channel,thread_ts,scope_revision,
   connection_id,connection_revision,plugin_revision,grant_resource,personal_grant_generation,
   binding_id,project_id,issue_id,linear_user_id,linear_organization_id,binding_revision,
   scope_tag,issue_identifier,personal_connection_revision)
SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22
FROM fence
ON CONFLICT (team_id,generation,subscription,workspace_id,project_id,issue_id) DO UPDATE
SET issue_id=EXCLUDED.issue_id
WHERE linear_paws_notification_origins.actor=EXCLUDED.actor
  AND linear_paws_notification_origins.channel=EXCLUDED.channel
  AND linear_paws_notification_origins.thread_ts=EXCLUDED.thread_ts
  AND linear_paws_notification_origins.scope_revision=EXCLUDED.scope_revision
  AND linear_paws_notification_origins.connection_id=EXCLUDED.connection_id
  AND linear_paws_notification_origins.connection_revision=EXCLUDED.connection_revision
  AND linear_paws_notification_origins.plugin_revision=EXCLUDED.plugin_revision
  AND linear_paws_notification_origins.grant_resource=EXCLUDED.grant_resource
  AND linear_paws_notification_origins.personal_grant_generation=EXCLUDED.personal_grant_generation
  AND linear_paws_notification_origins.personal_connection_revision=EXCLUDED.personal_connection_revision
  AND linear_paws_notification_origins.binding_id=EXCLUDED.binding_id
  AND linear_paws_notification_origins.binding_revision=EXCLUDED.binding_revision
  AND linear_paws_notification_origins.linear_user_id=EXCLUDED.linear_user_id
  AND linear_paws_notification_origins.linear_organization_id=EXCLUDED.linear_organization_id
  AND linear_paws_notification_origins.scope_tag=EXCLUDED.scope_tag
  AND linear_paws_notification_origins.issue_identifier=EXCLUDED.issue_identifier
  AND linear_paws_notification_origins.expires_at>clock_timestamp()
