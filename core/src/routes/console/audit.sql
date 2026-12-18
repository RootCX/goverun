SELECT coalesce(json_agg(row_to_json(events) ORDER BY events.id::bigint DESC),'[]'::json)
FROM (
  SELECT e.app_id, e.id::text, e.at, e.kind, e.action, e.allowed, e.trace, e.parent_trace, e.actor, e.subject, e.delegator,
    u.email, e.permission,
    json_strip_nulls(json_build_object(
      'verb',e.details->>'verb', 'status',e.details->'status',
      'outcome',e.details->>'outcome', 'table',e.details->>'table',
      'record_id',e.details->>'record_id',
      'user',CASE WHEN e.kind='account' THEN e.details->>'user' END,
      'operation',CASE WHEN e.kind='account' THEN e.details->>'operation' END
    )) AS details
  FROM rootcx_system.governance_evidence e LEFT JOIN rootcx_system.users u ON e.actor=u.id
  WHERE e.app_id=$1
    AND ($2='' OR u.email=$2 OR e.actor::text=$2
        OR (e.kind='account' AND (e.subject::text=$2 OR e.details->>'user'=$2)))
    AND ($3=0 OR e.at>=now()-make_interval(secs=>$3::integer))
    AND ($4::uuid IS NULL OR e.trace=$4 OR e.parent_trace=$4)
    AND CASE
      WHEN $5='changes' THEN e.kind='write'
      WHEN $5='requests' THEN e.kind='response'
      WHEN $5='denied' THEN e.allowed=false OR (e.kind='response' AND e.details->>'status' IN ('401','403'))
      WHEN $4 IS NOT NULL THEN true
      ELSE e.kind IN ('write','deployment','identity','import','rbac','account') OR e.allowed=false
        OR (e.kind='response' AND (e.action='web' OR e.details->>'status' ~ '^[45]'))
        OR (e.kind='installation' AND e.action='app_installations.INSERT')
    END
    AND ($4 IS NOT NULL OR $5='requests' OR e.kind<>'response' OR NOT EXISTS (
      SELECT 1 FROM rootcx_system.governance_evidence other
      WHERE other.app_id=e.app_id AND other.trace=e.trace
        AND ((other.allowed=false AND other.action=e.action AND e.details->>'status' IN ('401','403'))
          OR (other.kind='write' AND e.details->>'status' ~ '^[23]'))
    ))
  ORDER BY e.id DESC LIMIT $6::int
) events
