import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { basename } from 'node:path'

const reserved = /^(core|postgres|rootcx|pooled|public|information_schema|rootcx_system|rootcx_ext|pgmq|cron|control|operator)$|^pg_/

export function appId(name, company = false) {
  const id = name.replaceAll('-', '_')
  if (id.length > (company ? 41 : 31) || !/^[a-z][a-z0-9_]*$/.test(id) || reserved.test(id))
    throw new Error('Use a lowercase app name starting with a letter, or pass --app <name>.')
  return id
}

// Only infer names for undeclared local apps. Never rewrite a policy or an explicit ID.
export function directoryId(directory) {
  const name = basename(directory)
  const id = name.toLowerCase().replaceAll('-', '_')
  if (/^[a-z][a-z0-9_]{0,30}$/.test(id) && !reserved.test(id)) return id
  const label = id.replace(/[^a-z0-9]+/g, '_').slice(0, 15).replace(/^_+|_+$/g, '')
  const suffix = createHash('sha256').update(name).digest('hex').slice(0, 10)
  return ['app', label, suffix].filter(Boolean).join('_')
}

export function localDocker() {
  const { PATH, HOME, DOCKER_CONFIG, DOCKER_CONTEXT, DOCKER_HOST } = process.env
  const env = { PATH, HOME, DOCKER_CONFIG }
  const host = (!DOCKER_CONTEXT && DOCKER_HOST) || spawnSync('docker',
    ['context','inspect',...(DOCKER_CONTEXT ? [DOCKER_CONTEXT] : []),'--format','{{.Endpoints.docker.Host}}'],
    { env, encoding:'utf8', timeout:10000 }).stdout?.trim()
  if (!host?.startsWith('unix:///')) throw new Error('Goverun requires a local Docker socket.')
  return { ...env, DOCKER_HOST:host }
}

// Use the same local operator boundary as Compose. Never use a development
// database, forward a session token, or run diagnostics on a remote engine.
export function localProject(project) {
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(project)) throw new Error('Invalid local project name.')
  const env = localDocker()
  function docker(args, input) {
    const result = spawnSync('docker',args,{env,input,encoding:'utf8',timeout:15000,maxBuffer:4194304})
    if (result.error?.code === 'ENOENT') throw new Error('Install Docker to inspect local apps.')
    if (result.status !== 0) throw new Error(input
      ? 'Could not read the local governance records. Check the server version and database status.'
      : 'Could not reach Docker. Start Docker and try again.')
    return result.stdout.trim()
  }
  const format = '{{.ID}}\t{{.Label "com.docker.compose.service"}}\t{{.State}}\t{{.Status}}\t{{.Ports}}\t{{.Label "io.goverun.deployment"}}'
  const output = docker(['ps','--all','--no-trunc','--filter','label=com.docker.compose.project='+project,'--format',format])
  const services = new Map()
  for (const line of output.split('\n')) {
    if (!line) continue
    const [id,service,state,status,ports='',deployment] = line.split('\t')
    if (!/^(core|postgres|(web|sql)-[a-z][a-z0-9-]{0,30})$/.test(service)) continue
    if (!/^[a-f0-9]{64}$/.test(id) || services.has(service)) throw new Error('Unexpected Docker services in '+project+'. Check docker ps -a.')
    const health = /\((unhealthy|health: starting)\)/.exec(status)?.[1]
    services.set(service,{id, state:health ? (health === 'unhealthy' ? health : 'starting') : state,ports,deployment})
  }
  const core = services.get('core')
  const postgres = services.get('postgres')
  const port = core?.ports.match(/127\.0\.0\.1:(\d+)->9101\/tcp/)?.[1]
  const apps = []
  for (const [service,web] of services) {
    if (!service.startsWith('web-')) continue
    const slug = service.slice(4)
    const connector = services.get('sql-'+slug)
    const components = {web:web.state,core:core?.state ?? 'missing',postgres:postgres?.state ?? 'missing'}
    if (connector || web.deployment) components.connector = connector?.state ?? 'missing'
    const status = ['exited','created','dead'].includes(web.state) ? 'stopped'
      : Object.values(components).every(s => s === 'running') ? 'running'
      : Object.values(components).includes('starting') ? 'starting' : 'degraded'
    apps.push({app:slug.replaceAll('-','_'),status,components,
      url:port ? 'http://'+slug+'.localhost:'+port : null})
  }
  apps.sort((a,b) => a.app.localeCompare(b.app))

  function query(sql, variables) {
    if (postgres?.state !== 'running') throw new Error('The local database is unavailable. Run goverun up and retry.')
    // Variables are quoted by psql as SQL literals. Only fixed projections
    // leave the database. In particular never return row values or tokens.
    const params = Object.entries(variables).flatMap(([k,v]) => ['-v',k+'='+v])
    const shell = 'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -X -qAtw -h postgres -U "$POSTGRES_USER" -d "$POSTGRES_DB" -v ON_ERROR_STOP=1 "$@"'
    const result = docker(['exec','-i','-e','PGOPTIONS=-c default_transaction_read_only=on -c statement_timeout=5000',
      postgres.id,'sh','-c',shell,'psql',...params],
      'BEGIN READ ONLY;\nSET LOCAL search_path = pg_catalog, rootcx_system;\n'+sql+';\nROLLBACK;\n')
    return JSON.parse(result)
  }
  function logs(app,tail,follow) {
    const web = services.get('web-'+app.replaceAll('_','-'))
    const args = ['logs','--tail',tail,...(follow ? ['--follow'] : []),web.id]
    const child = spawnSync('docker',args,{env,stdio:'inherit'})
    if (child.status !== 0 && child.signal !== 'SIGINT') throw new Error('Could not read the app logs.')
  }
  return {apps,query,logs}
}

export const description = `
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
)`

// Local test identities have one role per app. Show the actual grants rather
// than reconstructing a role name from the policy the developer proposed.
export const access = `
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
)`

export const activity = `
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
) events`
