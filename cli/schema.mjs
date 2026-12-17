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
    OR EXISTS (SELECT FROM pg_constraint f LEFT JOIN pg_class p ON p.oid=f.confrelid
      LEFT JOIN pg_attribute a ON a.attrelid=p.oid AND a.attnum=f.confkey[1]
      WHERE f.conrelid=c.oid AND (f.condeferrable OR NOT f.convalidated
        OR f.contype NOT IN ('p','n','u','f') OR (f.contype='f' AND (
          p.relnamespace<>n.oid OR cardinality(f.conkey)<>1 OR a.attname IS DISTINCT FROM 'id'
          OR f.confmatchtype<>'s' OR f.confdeltype NOT IN ('a','r') OR f.confupdtype NOT IN ('a','r')))))
    OR EXISTS (
      SELECT FROM pg_index i
      JOIN pg_class ix ON ix.oid=i.indexrelid JOIN pg_am am ON am.oid=ix.relam
      WHERE i.indrelid=c.oid AND (NOT i.indisvalid OR NOT i.indisready OR NOT i.indislive
        OR NOT i.indimmediate OR i.indnullsnotdistinct OR i.indnatts>8 OR i.indnkeyatts<>i.indnatts
        OR i.indpred IS NOT NULL OR i.indexprs IS NOT NULL OR am.amname<>'btree'
        OR i.indisclustered OR i.indisreplident OR EXISTS (
          SELECT FROM generate_series(0,i.indnatts-1) k
          JOIN pg_opclass op ON op.oid=i.indclass[k]
          JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=i.indkey[k]
          WHERE i.indoption[k]<>0 OR NOT op.opcdefault OR op.opcnamespace<>'pg_catalog'::regnamespace
            OR i.indcollation[k]<>a.attcollation)))
    OR NOT EXISTS (SELECT FROM pg_index i JOIN pg_attribute a
      ON a.attrelid=c.oid AND a.attnum=i.indkey[0]
      WHERE i.indrelid=c.oid AND i.indisprimary AND i.indnatts=1 AND a.attname='id'),
  'indexes', (SELECT coalesce(jsonb_agg(jsonb_build_object('unique',i.indisunique,'columns',ARRAY(
      SELECT a.attname FROM unnest(i.indkey) WITH ORDINALITY k(num,pos)
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.num ORDER BY k.pos))), '[]'::jsonb)
      FROM pg_index i WHERE i.indrelid=c.oid AND NOT i.indisprimary),
  'references', (SELECT coalesce(jsonb_agg(jsonb_build_object('column',a.attname,'table',p.relname)), '[]'::jsonb)
      FROM pg_constraint f JOIN pg_class p ON p.oid=f.confrelid
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=f.conkey[1]
      WHERE f.conrelid=c.oid AND f.contype='f'),
  'columns', (SELECT jsonb_agg(jsonb_build_object(
      'name',a.attname, 'type',format_type(a.atttypid,a.atttypmod),
      'required',a.attnotnull, 'default',CASE
        WHEN a.attgenerated <> '' OR t.typnamespace <> 'pg_catalog'::regnamespace
          OR a.attcollation <> t.typcollation OR a.attndims > 1 THEN 'unsupported'
        WHEN a.attname='id' AND a.atttypid IN (20,23) AND seq.seqtypid=a.atttypid
          AND seq.seqstart=1 AND seq.seqincrement=1 AND seq.seqmin=1 AND NOT seq.seqcycle
          AND seq.seqmax=CASE WHEN a.atttypid=20 THEN 9223372036854775807 ELSE 2147483647 END
          AND (a.attidentity IN ('a','d') OR pg_get_expr(d.adbin,d.adrelid)=
            format('nextval(%L::regclass)',seq.seqrelid::regclass::text)) THEN 'identity'
        WHEN a.attidentity<>'' THEN 'unsupported'
        WHEN d.oid IS NULL THEN NULL
        WHEN a.attname='id' AND pg_get_expr(d.adbin,d.adrelid)='gen_random_uuid()' THEN 'uuid'
        WHEN a.atttypid IN (1114,1184) AND pg_get_expr(d.adbin,d.adrelid) IN ('now()','CURRENT_TIMESTAMP') THEN 'now'
        WHEN a.atttypid=16 AND pg_get_expr(d.adbin,d.adrelid) IN ('true','false') THEN pg_get_expr(d.adbin,d.adrelid)
        ELSE 'unsupported' END) ORDER BY a.attname COLLATE "C")
    FROM pg_attribute a JOIN pg_type t ON t.oid=a.atttypid
    LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
    LEFT JOIN pg_sequence seq ON seq.seqrelid=CASE WHEN a.attname='id' AND a.atttypid IN (20,23)
        THEN pg_get_serial_sequence(format('%I.%I',n.nspname,c.relname),a.attname)::regclass END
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
const history = new Set(['alembic_version','flyway_schema_history','schema_migrations','_prisma_migrations'])
const safe = name => typeof name === 'string' && /^[a-z][a-z0-9_]{0,62}$/.test(name)
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value)

function supported(column) {
  const {name, type, required, default: value} = column
  if (!safe(name) || typeof required !== 'boolean') return false
  if (name === 'id') return required && ((type === 'uuid' && (value === 'uuid' || value === null))
    || (['integer','bigint'].includes(type) && value === 'identity'))
  if (['created_at','updated_at'].includes(name))
    return type === 'timestamp with time zone' && required && value === 'now'
  if (/^timestamp(\([0-6]\))? (with|without) time zone$/.test(type)) return value === null || value === 'now'
  if (value !== null && !(type === 'boolean' && ['true','false'].includes(value))) return false
  const varchar = /^character varying\(([1-9]\d*)\)$/.exec(type)
  const numeric = /^numeric\(([1-9]\d*),(0|[1-9]\d*)\)$/.exec(type)
  return ['boolean','integer','bigint','smallint','character varying','text','text[]','date','uuid','timestamp with time zone','numeric','jsonb','double precision'].includes(type)
    || (varchar && Number(varchar[1]) <= 10485760)
    || (numeric && Number(numeric[1]) <= 1000 && Number(numeric[2]) <= Number(numeric[1]))
}

// Fail before rotating the local connector. Core revalidates the contract
// independently because a deployment need not come from this CLI.
function validatePolicy(name, grants, columns) {
  if (!object(grants) || Object.keys(grants).some(k => !['owner','select','insert','update','delete'].includes(k))
      || ('delete' in grants && typeof grants.delete !== 'boolean'))
    throw new Error(name + ': only owner, select, insert, update and delete belong in governance.json.')
  const { owner, select = [], insert = [], update = [] } = grants
  if (owner === 'id' || !columns.some(c => c.name === owner && ['uuid','text'].includes(c.type) && c.required))
    throw new Error('Confirm a non-null UUID or text row owner for ' + name + ' in governance.json.')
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
  for (const [name, { columns, unsupported }] of Object.entries(inspect(schema))) {
    if (history.has(name)) continue
    const owners = columns?.filter(c => ['uuid','text'].includes(c.type) && c.required && /^(user|employee|owner)_id$/.test(c.name))
    if (unsupported || !safe(name) || !columns?.length || !columns.every(supported)) {
      console.warn('Skipped unsupported relation ' + JSON.stringify(name))
      continue
    }
    tables[name] = {owner: owners.length === 1 ? owners[0].name : '', select: [], insert: [], update: [], delete: false}
    console.log(name + '   ' + columns.map(c => c.name).join('  '))
  }
  if (!Object.keys(tables).length) throw new Error('No supported tables. Use an ordinary table with a UUID or generated integer id primary key.')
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
      throw new Error(name + ' requires review. Expected a UUID or generated integer id primary key and supported columns without custom defaults, unsupported indexes, triggers or cascading foreign keys.')
    validatePolicy(name, grants, source.columns)
    const { indexes = [], references = [] } = source
    for (const index of indexes) {
      if (index.unique && !index.columns.includes(grants.owner))
        throw new Error(name + ': unique keys must include the row owner.')
    }
    for (const ref of references) {
      if (!Object.hasOwn(input.tables, ref.table))
        throw new Error(name + ': the parent table must also be governed.')
    }
    tables[name] = {...grants, columns: source.columns, indexes, references}
    console.log('Inspected ' + name + ' · ' + source.columns.length + ' columns')
  }
  if (!Object.keys(tables).length) throw new Error('Choose at least one table in governance.json.')
  for (const name of Object.keys(found)) {
    if (!Object.hasOwn(tables,name) && !history.has(name))
      console.warn('Excluded from deployment ' + JSON.stringify(name))
  }
  return {version:1, tables}
}
