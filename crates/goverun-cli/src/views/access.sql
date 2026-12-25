WITH roles AS (
  SELECT substring(name FROM length('local:'||:'app'||':')+1) AS username, permissions
  FROM rbac_roles WHERE starts_with(name,'local:'||:'app'||':')
), users AS (
  SELECT username,u.id,u.disabled_at, i.user_id IS NOT NULL AS linked,
    EXISTS(SELECT FROM orm_profile_holds h WHERE h.app_id=:'app' AND h.user_id=u.id) AS held,
    CASE WHEN u.id IS NULL THEN permissions ELSE resolve_permissions(u.id) END AS rights
  FROM roles LEFT JOIN rootcx_system.users u ON u.email=username||'@'||:'app'||'.test'
  LEFT JOIN orm_identities i ON i.app_id=:'app' AND i.user_id=u.id
  WHERE :'who'='' OR username=:'who'
)
SELECT json_build_object(
  'needsLink', EXISTS(SELECT 1 FROM orm_contracts c JOIN orm_revisions r ON r.id=c.revision,
    jsonb_each(r.contract->'tables') t WHERE c.app_id=:'app' AND t.value->>'scope'='mapped'),
  'autoProvision', EXISTS(SELECT FROM orm_contracts WHERE app_id=:'app' AND profile_table IS NOT NULL),
  'users', ARRAY(SELECT json_build_object(
    'user',username, 'linked',linked, 'held',held, 'pending',id IS NULL, 'disabled',disabled_at IS NOT NULL,
    'invoke',disabled_at IS NULL AND match_permission(rights,'app:'||:'app'||':invoke'),
    'grants',ARRAY(SELECT DISTINCT substring(p FROM length('app:'||:'app'||':')+1)
      FROM unnest(rights) p WHERE starts_with(p,'app:'||:'app'||':') AND p<>'app:'||:'app'||':invoke' ORDER BY 1),
    'wildcard',match_permission(rights,'app:'||:'app'||':*')
  ) FROM users ORDER BY username)
);
