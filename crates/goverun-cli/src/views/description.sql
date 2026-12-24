WITH active AS (
  SELECT i.generation, i.installed_at, w.installation IS NOT NULL AS registered, c.enabled, r.contract
  FROM app_installations i
  LEFT JOIN pooled.workloads w ON w.installation=i.id
  LEFT JOIN orm_contracts c ON c.app_id=i.app_id
  LEFT JOIN orm_revisions r ON r.id=c.revision AND r.app_id=i.app_id
  WHERE i.app_id=:'app' AND i.active
), resources AS (
  SELECT t.relname AS name, t.relrowsecurity AND t.relforcerowsecurity AS enforced,
    a.contract->'tables'->t.relname->>'scope' AS scope,
    a.contract->'tables'->t.relname->>'owner' AS owner
  FROM pg_class t JOIN pg_namespace n ON n.oid=t.relnamespace
  LEFT JOIN active a ON true WHERE n.nspname=:'app' AND t.relkind IN ('r','p')
)
SELECT json_build_object(
  'generation', (SELECT generation FROM active),
  'installedAt', (SELECT installed_at FROM active),
  'registered', coalesce((SELECT registered FROM active),false),
  'policyEnabled', (SELECT enabled FROM active),
  'tables', ARRAY(SELECT row_to_json(r) FROM resources r ORDER BY name),
  'lastRequest', (SELECT started_at FROM pooled.http_audit WHERE source_app=:'app' AND route='web' ORDER BY started_at DESC LIMIT 1),
  'lastWrite', (SELECT at FROM governance_evidence WHERE app_id=:'app' AND kind='write' ORDER BY id DESC LIMIT 1)
);
