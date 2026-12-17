import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

// Treat the source as untrusted. Only the local process sees its credentials.
// No user relations, rows, expressions, SQL fragments or credentials cross the API.
const catalog = `
BEGIN READ ONLY;
SET LOCAL search_path = pg_catalog;
SET LOCAL statement_timeout = '10s';
SELECT coalesce(jsonb_object_agg(c.relname, jsonb_build_object(
  'unsupported', c.relkind <> 'r' OR c.relispartition OR c.relpersistence <> 'p'
    OR c.relrowsecurity OR c.relhasrules OR EXISTS (
      SELECT FROM pg_inherits WHERE inhrelid=c.oid OR inhparent=c.oid)
    OR EXISTS (SELECT FROM pg_trigger WHERE tgrelid=c.oid AND NOT tgisinternal)
    OR EXISTS (SELECT FROM pg_constraint WHERE conrelid=c.oid AND contype NOT IN ('p','n'))
    OR EXISTS (
      SELECT FROM pg_index i
      JOIN pg_class ix ON ix.oid=i.indexrelid JOIN pg_am am ON am.oid=ix.relam
      LEFT JOIN pg_opclass op ON op.oid=i.indclass[0]
      LEFT JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=i.indkey[0]
      WHERE i.indrelid=c.oid AND NOT i.indisprimary
        AND (NOT i.indisvalid OR NOT i.indisready OR NOT i.indislive OR i.indisunique
          OR i.indnkeyatts<>1 OR i.indnatts<>1 OR i.indpred IS NOT NULL OR i.indexprs IS NOT NULL
          OR am.amname<>'btree' OR i.indoption[0]<>0 OR i.indisclustered OR i.indisreplident
          OR op.opcdefault IS NOT TRUE OR op.opcnamespace<>'pg_catalog'::regnamespace
          OR op.opcintype<>'uuid'::regtype OR a.attnotnull IS NOT TRUE OR a.atttypid<>'uuid'::regtype))
    OR NOT EXISTS (SELECT FROM pg_index i JOIN pg_attribute a
      ON a.attrelid=c.oid AND a.attnum=i.indkey[0]
      WHERE i.indrelid=c.oid AND i.indisprimary AND i.indnatts=1 AND a.attname='id' AND a.atttypid=2950),
  -- Core already creates a plain btree on the owner. Never copy index SQL.
  'indexed', (SELECT coalesce(jsonb_agg(a.attname),'[]'::jsonb) FROM pg_index i JOIN pg_attribute a
    ON a.attrelid=c.oid AND a.attnum=i.indkey[0] WHERE i.indrelid=c.oid AND NOT i.indisprimary),
  'columns', (SELECT jsonb_agg(jsonb_build_object(
      'name',a.attname, 'type',format_type(a.atttypid,a.atttypmod),
      'required',a.attnotnull, 'default',CASE
        WHEN a.attgenerated <> '' OR a.attidentity <> '' OR t.typnamespace <> 'pg_catalog'::regnamespace
          OR a.attcollation <> t.typcollation OR a.attndims > 1 THEN 'unsupported'
        WHEN d.oid IS NULL THEN NULL
        WHEN a.attname='id' AND pg_get_expr(d.adbin,d.adrelid)='gen_random_uuid()' THEN 'uuid'
        WHEN a.attname IN ('created_at','updated_at') AND pg_get_expr(d.adbin,d.adrelid) IN ('now()','CURRENT_TIMESTAMP') THEN 'now'
        WHEN a.atttypid=16 AND pg_get_expr(d.adbin,d.adrelid) IN ('true','false') THEN pg_get_expr(d.adbin,d.adrelid)
        ELSE 'unsupported' END) ORDER BY a.attname COLLATE "C")
    FROM pg_attribute a JOIN pg_type t ON t.oid=a.atttypid
    LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
    WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped)
)), '{}'::jsonb)
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname=:'source' AND c.relkind IN ('r','p','v','m','f');
COMMIT;`

function inspect(schema, url = process.env.GOVERUN_DEV_DATABASE_URL) {
  if (!url || !/^postgres(ql)?:\/\//.test(url)) throw new Error('Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database.')
  if (!/^[a-z][a-z0-9_]{0,62}$/.test(schema)) throw new Error('Invalid source schema.')
  // PGDATABASE on its own does not parse a connection URI. Use the
  // individual libpq settings so passwords never appear in argv.
  let pg
  try {
    const source = new URL(url)
    const database = decodeURIComponent(source.pathname.slice(1))
    if (!source.hostname || !database || source.hash || !source.username || source.pathname.slice(1).includes('/')) throw new Error()
    pg = { PGHOST:source.hostname.replace(/^\[|\]$/g,''), PGPORT:source.port || '5432',
      PGUSER:decodeURIComponent(source.username), PGPASSWORD:decodeURIComponent(source.password),
      PGDATABASE:database, PGCONNECT_TIMEOUT:'5', PGPASSFILE:'/dev/null' }
    for (const [k,v] of source.searchParams) {
      if (!['sslmode','sslrootcert','sslcert','sslkey','channel_binding'].includes(k)) throw new Error()
      pg['PG' + k.toUpperCase()] = v
    }
  } catch {
    throw new Error('Use a PostgreSQL URL with a host, user and database. Pass the schema separately with --schema.')
  }
  const result = spawnSync('psql', ['-XqAtw', '-v', 'ON_ERROR_STOP=1', '-v', 'source=' + schema], {
    input: catalog, encoding: 'utf8', timeout: 20000, maxBuffer: 4194304,
    env: {PATH:process.env.PATH, HOME:process.env.HOME, ...pg}
  })
  if (result.error?.code === 'ENOENT') throw new Error('Install the PostgreSQL client (psql) to inspect a development schema.')
  if (result.status !== 0) throw new Error('Could not inspect the development database. Check the URL, connection and catalog permissions.')
  return JSON.parse(result.stdout)
}

const file = 'governance.json'
const safe = name => typeof name === 'string' && /^[a-z][a-z0-9_]{0,62}$/.test(name)
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value)

function supported(column) {
  const {name, type, required, default: value} = column
  if (!safe(name) || typeof required !== 'boolean') return false
  if (name === 'id') return type === 'uuid' && required && (value === 'uuid' || value === null)
  if (['created_at','updated_at'].includes(name))
    return type === 'timestamp with time zone' && required && value === 'now'
  if (value !== null && !(type === 'boolean' && ['true','false'].includes(value))) return false
  return ['boolean','text','text[]','date','uuid','timestamp with time zone','numeric','jsonb','double precision'].includes(type)
    || /^numeric\([1-9]\d*,\d+\)$/.test(type)
}

// Fail before rotating the local connector. Core revalidates the contract
// independently because a deployment need not come from this CLI.
function validatePolicy(name, grants, columns) {
  if (!object(grants) || Object.keys(grants).some(k => !['owner','select','insert','update','delete'].includes(k))
      || ('delete' in grants && typeof grants.delete !== 'boolean'))
    throw new Error(name + ': only owner, select, insert, update and delete belong in governance.json.')
  const { owner, select = [], insert = [], update = [] } = grants
  if (owner === 'id' || !columns.some(c => c.name === owner && c.type === 'uuid' && c.required))
    throw new Error('Confirm a non-null UUID row owner for ' + name + ' in governance.json.')
  const fields = columns.filter(c => !['created_at','updated_at'].includes(c.name))
  for (const list of [select, insert, update]) {
    if (!Array.isArray(list) || list.some(field => !fields.some(c => c.name === field)))
      throw new Error(name + ': use arrays of existing column names for grants.')
  }
  const visible = new Set(['id', owner, ...select])
  if ([...insert, ...update].some(field => field === 'id' || !visible.has(field)) || update.includes(owner))
    throw new Error(name + ': writes require readable columns. The id and owner are immutable.')
  if (insert.length && fields.some(c => c.name !== 'id' && c.required && c.default === null && !insert.includes(c.name)))
    throw new Error(name + ': include the owner and all required columns in insert.')
}

export function initPolicy(project, app, schema = 'public') {
  if (existsSync(join(project, 'manifest.json'))) throw new Error('Use either manifest.json or governance.json for the same project.')
  const tables = Object.create(null)
  for (const [name, { columns, unsupported, indexed = [] }] of Object.entries(inspect(schema))) {
    if (['alembic_version','flyway_schema_history','schema_migrations','_prisma_migrations'].includes(name)) continue
    const owners = columns?.filter(c => c.type === 'uuid' && c.required && /^(user|employee|owner)_id$/.test(c.name))
    if (unsupported || indexed.length > 1 || !safe(name) || !columns?.length || !columns.every(supported)) {
      console.warn('Skipped unsupported relation ' + JSON.stringify(name))
      continue
    }
    tables[name] = {owner: owners.length === 1 ? owners[0].name : '', select: [], insert: [], update: [], delete: false}
    console.log(name + '   ' + columns.map(c => c.name).join('  '))
  }
  if (!Object.keys(tables).length) throw new Error('No supported tables. Use an ordinary table with a UUID id primary key.')
  if (existsSync(join(project, file))) throw new Error('governance.json already exists. Deploy to inspect the schema again without replacing your policy.')
  writeFileSync(join(project, file), JSON.stringify({appId: app, schema, tables}, null, 2) + '\n', {flag: 'wx',mode:0o600})
  console.log('Review governance.json. Confirm each owner and list permitted columns. Other fields stay private.')
}

export function policy(project) {
  if (!existsSync(join(project, file))) return null
  if (existsSync(join(project, 'manifest.json'))) throw new Error('Use either manifest.json or governance.json.')
  const input = JSON.parse(readFileSync(join(project, file),'utf8'))
  if (!object(input) || !safe(input.appId) || !object(input.tables) || Object.keys(input).some(k => !['appId','schema','tables'].includes(k)))
    throw new Error('Invalid governance.json. Use goverun inspect to start a policy.')
  return input
}

export function snapshot(input, url) {
  const found = inspect(input.schema ?? 'public', url)
  const tables = Object.create(null)
  for (const [name, grants] of Object.entries(input.tables)) {
    const source = found[name]
    if (!safe(name) || !Object.hasOwn(found,name) || !source.columns?.length)
      throw new Error('Missing governed table ' + JSON.stringify(name))
    if (source.unsupported || !source.columns.every(supported))
      throw new Error(name + ' requires review. Expected a UUID id primary key and supported columns without custom defaults, extra indexes, triggers or foreign keys.')
    validatePolicy(name, grants, source.columns)
    const indexed = source.indexed ?? []
    if (indexed.length > 1 || indexed.some(key => key !== grants.owner))
      throw new Error(name + ': only one plain index matching the approved owner is supported.')
    tables[name] = {...grants, columns: source.columns}
    console.log('Inspected ' + name + ' · ' + source.columns.length + ' columns')
  }
  if (!Object.keys(tables).length) throw new Error('Choose at least one table in governance.json.')
  return {version:1, tables}
}
