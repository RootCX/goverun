SELECT coalesce(json_agg(row_to_json(events) ORDER BY events.id::bigint DESC),'[]'::json)
FROM (
  SELECT e.id::text, e.at, e.kind, e.action, e.allowed, e.trace, e.parent_trace, e.actor, e.subject, e.delegator,
    u.email, e.permission,
    json_strip_nulls(json_build_object(
      'verb',e.details->>'verb', 'status',e.details->'status',
      'outcome',e.details->>'outcome', 'table',e.details->>'table',
      'record_id',e.details->>'record_id',
      'user',target.name,
      'previousAccess',CASE WHEN e.kind='rbac' THEN coalesce(e.details->'before'->'permissions' ? ('app:'||:'app'||':invoke'),false) END,
      'access',CASE WHEN e.kind='rbac' THEN coalesce(e.details->'after'->'permissions' ? ('app:'||:'app'||':invoke'),false) END
    )) AS details
  FROM governance_evidence e LEFT JOIN rootcx_system.users u ON e.actor=u.id
  LEFT JOIN rootcx_system.users linked ON linked.id=CASE WHEN e.kind='identity' AND e.app_id=:'app'
    THEN coalesce(e.details->'after'->>'user_id',e.details->'before'->>'user_id')::uuid END
    AND split_part(linked.email,'@',2)=:'app'||'.test'
  CROSS JOIN LATERAL (SELECT CASE
    WHEN e.kind='identity' THEN split_part(linked.email,'@',1)
    WHEN e.kind='rbac' THEN substring(coalesce(e.details->'after'->>'name',e.details->'before'->>'name')
      FROM '^local:'||:'app'||':([a-z][a-z0-9_]{0,30})$')
    END AS name) target
  WHERE (e.app_id=:'app' OR (e.app_id IS NULL AND e.kind='rbac' AND target.name IS NOT NULL))
    AND (:'who'='' OR u.email=:'who'||'@'||:'app'||'.test' OR target.name=:'who')
    AND (:'seconds'='0' OR e.at>=now()-make_interval(secs=>:'seconds'::integer))
    AND (:'trace'='' OR e.trace=nullif(:'trace','')::uuid OR e.parent_trace=nullif(:'trace','')::uuid)
    AND CASE
      WHEN :'mode'='changes' THEN e.kind='write'
      WHEN :'mode'='requests' THEN e.kind='response'
      WHEN :'mode'='denied' THEN e.allowed=false OR (e.kind='response' AND e.details->>'status' IN ('401','403'))
      WHEN :'trace'<>'' THEN true
      ELSE e.kind IN ('write','deployment','identity','import','rbac') OR e.allowed=false
        OR (e.kind='response' AND (e.action='web' OR e.details->>'status' ~ '^[45]'))
        OR (e.kind='installation' AND e.action='app_installations.INSERT')
    END
    AND (:'trace'<>'' OR :'mode'='requests' OR e.kind<>'response' OR NOT EXISTS (
      SELECT 1 FROM governance_evidence other
      WHERE other.app_id=e.app_id AND other.trace=e.trace
        AND ((other.allowed=false AND other.action=e.action AND e.details->>'status' IN ('401','403'))
          OR (other.kind='write' AND e.details->>'status' ~ '^[23]'))
    ))
  ORDER BY e.id DESC LIMIT :'count'::int
) events;
