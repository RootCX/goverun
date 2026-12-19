WITH people AS MATERIALIZED (
  SELECT u.id, u.email, u.kind, u.disabled_at, i.user_id IS NOT NULL AS linked,
    EXISTS(SELECT FROM rootcx_system.orm_profile_holds h WHERE h.app_id=$1 AND h.user_id=u.id) AS held,
    rootcx_system.resolve_permissions(u.id) AS rights
  FROM rootcx_system.users u
  LEFT JOIN rootcx_system.orm_identities i ON i.app_id=$1 AND i.user_id=u.id
  WHERE NOT u.is_system AND ($2='' OR u.email=$2 OR u.id::text=$2)
), members AS (
  SELECT *, rootcx_system.match_permission(rights,'app:'||$1||':invoke') AS invoke,
    ARRAY(SELECT DISTINCT substring(p FROM length('app:'||$1||':')+1)
      FROM unnest(rights) p WHERE starts_with(p,'app:'||$1||':') AND p<>'app:'||$1||':invoke' ORDER BY 1) AS grants
  FROM people
)
SELECT json_build_object(
  'app',$1::text,
  'autoProvision', EXISTS(SELECT FROM rootcx_system.orm_contracts WHERE app_id=$1 AND profile_table IS NOT NULL),
  'needsLink', EXISTS(SELECT 1 FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision,
    jsonb_each(r.contract->'tables') t WHERE c.app_id=$1 AND t.value->>'scope'='mapped'),
  'users', ARRAY(SELECT json_build_object(
    'user',coalesce(email,id::text), 'kind',kind, 'linked',linked, 'held',held, 'disabled',disabled_at IS NOT NULL,
    'invoke',disabled_at IS NULL AND invoke, 'grants',grants,
    'wildcard',rootcx_system.match_permission(rights,'app:'||$1||':*')
  ) FROM members WHERE invoke OR linked OR held OR cardinality(grants)>0 ORDER BY email,id LIMIT 1001)
)
