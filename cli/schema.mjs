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
        OR f.contype NOT IN ('p','n','u','f','c')
        OR (f.contype='c' AND (cardinality(f.conkey) IS DISTINCT FROM 1 OR f.connoinherit OR NOT f.conislocal
          OR f.coninhcount<>0 OR EXISTS (SELECT FROM pg_depend d WHERE d.classid='pg_constraint'::regclass
            AND d.objid=f.oid AND (d.refclassid<>'pg_class'::regclass OR d.refobjid<>c.oid OR d.refobjsubid<>f.conkey[1])))) OR (f.contype='f' AND (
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
  'checks', (SELECT coalesce(jsonb_agg(jsonb_build_object(
      'column',a.attname,'identifier',quote_ident(a.attname),'expression',pg_get_expr(f.conbin,c.oid))), '[]'::jsonb)
      FROM pg_constraint f LEFT JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=f.conkey[1]
      WHERE f.conrelid=c.oid AND f.contype='c'),
  'indexes', (SELECT coalesce(jsonb_agg(jsonb_build_object('unique',i.indisunique,'columns',ARRAY(
      SELECT a.attname FROM unnest(i.indkey) WITH ORDINALITY k(num,pos)
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.num ORDER BY k.pos))), '[]'::jsonb)
      FROM pg_index i WHERE i.indrelid=c.oid AND NOT i.indisprimary),
  'references', (SELECT coalesce(jsonb_agg(jsonb_build_object('column',a.attname,'table',p.relname)), '[]'::jsonb)
      FROM pg_constraint f JOIN pg_class p ON p.oid=f.confrelid
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=f.conkey[1]
      WHERE f.conrelid=c.oid AND f.contype='f'),
  'columns', (SELECT jsonb_agg(jsonb_build_object(
      'name',a.attname, 'type',CASE WHEN t.typtype='e' THEN 'enum' ELSE format_type(a.atttypid,a.atttypmod) END,
      'required',a.attnotnull, 'default',CASE
        WHEN a.attgenerated <> '' OR a.attcollation <> t.typcollation OR a.attndims > 1 THEN '!unsupported'
        WHEN t.typtype='e' AND t.typnamespace=n.oid THEN
          CASE WHEN d.oid IS NOT NULL THEN coalesce((SELECT e.enumlabel::text FROM pg_enum e
            WHERE e.enumtypid=t.oid AND pg_get_expr(d.adbin,d.adrelid)=
              format('%L::%s',e.enumlabel,format_type(t.oid,NULL))), '!unsupported') END
        WHEN t.typnamespace <> 'pg_catalog'::regnamespace THEN '!unsupported'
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
        ELSE 'unsupported' END)
      || CASE WHEN t.typtype='e' THEN jsonb_build_object('enumName',t.typname,'enumValues',
        (SELECT jsonb_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid=t.oid))
        ELSE '{}'::jsonb END ORDER BY a.attname COLLATE "C")
    FROM pg_attribute a JOIN pg_type t ON t.oid=a.atttypid
    LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
    LEFT JOIN pg_sequence seq ON seq.seqrelid=CASE WHEN a.attname='id' AND a.atttypid IN (20,23)
        THEN pg_get_serial_sequence(format('%I.%I',n.nspname,c.relname),a.attname)::regclass END
    WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped)
)), '{}'::jsonb)
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname=:'source' AND c.relkind IN ('r','p','v','m','f');
COMMIT;`

function readCatalog(schema, url = process.env.GOVERUN_DEV_DATABASE_URL) {
  if (!/^[a-z][a-z0-9_]{0,62}$/.test(schema)) throw new Error('Invalid source schema.')
  if (typeof url?.inspect === 'function') return url.inspect(schema, catalog)
  if (!url || !/^postgres(ql)?:\/\//.test(url)) throw new Error('Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database, or use inspect --compose SERVICE --link.')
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

const identifier = name => typeof name === 'string' && /^[a-zA-Z][a-zA-Z0-9_]{0,62}$/.test(name)
const scopes = ['user', 'mapped', 'shared', 'parent']
const column = (table, name) => table.columns.find(c => c.name === name)

const timestamp = type => /^timestamp(\([0-6]\))? (with|without) time zone$/.test(type)
const systemClock = c => ['created_at','updated_at'].includes(c.name) && c.default === 'now'
const labels = values => Array.isArray(values) && values.length > 0 && values.length <= 128
  && new Set(values).size === values.length
  && values.every(v => typeof v === 'string' && /^[A-Za-z0-9_][A-Za-z0-9_ -]{0,62}$/.test(v))

// Match the complete PostgreSQL representation, never just tokens inside it.
// Expressions stay local. The wire contract contains only validated labels.
function inspect(schema, url) {
  const tables = readCatalog(schema,url)
  for (const table of Object.values(tables)) {
    const {checks = []} = table
    delete table.checks
    if (table.unsupported) continue
    for (const {column:name,identifier:id,expression:expr} of checks) {
      const field = column(table,name)
      if (!field || field.allowedValues || typeof expr !== 'string' || expr.length > 16384
          || (id !== name && id !== '"'+name+'"')) {
        table.unsupported = true
        break
      }
      const values = Array.from(expr.matchAll(/'([A-Za-z0-9_][A-Za-z0-9_ -]{0,62})'/g), m=>m[1])
      const list = type => values.map(v=>"'"+v+"'::"+type).join(', ')
      const text = field.type === 'text'
      const left = text ? id : '('+id+')::text'
      const valid = expr === '('+left+' = ANY (ARRAY['+list('text')+']))'
        || (!text && expr === '('+left+' = ANY ((ARRAY['+list('character varying')+'])::text[]))')
        || (values.length === 1 && expr === '('+left+' = '+list('text')+')')
      if (!valid || !labels(values)) {
        table.unsupported = true
        break
      }
      field.allowedValues = values
    }
  }
  return tables
}

function supported(column, version) {
  const {name, type, required, default: value, enumName, enumValues} = column
  if (!(version === 2 ? identifier : safe)(name) || typeof required !== 'boolean') return false
  if (column.allowedValues !== undefined && (version !== 2 || !labels(column.allowedValues)
      || (type !== 'text' && !/^character varying(?:\(\d+\))?$/.test(type)))) return false
  if (name === 'id') return required && ((type === 'uuid' && (value === 'uuid' || value === null))
    || (['integer','bigint'].includes(type) && value === 'identity'))
  if (['created_at','updated_at'].includes(name))
    return (required && type === 'timestamp with time zone' && value === 'now')
      || (version === 2 && timestamp(type) && value === null)
  if (type === 'enum') return version === 2 && identifier(enumName)
    && labels(enumValues)
    && (value === null || enumValues.includes(value))
  if (timestamp(type)) return value === null || value === 'now'
  if (value !== null && !(type === 'boolean' && ['true','false'].includes(value))) return false
  const varchar = /^character varying\(([1-9]\d*)\)$/.exec(type)
  const numeric = /^numeric\(([1-9]\d*),(0|[1-9]\d*)\)$/.exec(type)
  return ['boolean','integer','bigint','smallint','character varying','text','text[]','date','uuid','timestamp with time zone','numeric','jsonb','double precision'].includes(type)
    || (varchar && Number(varchar[1]) <= 10485760)
    || (numeric && Number(numeric[1]) <= 1000 && Number(numeric[2]) <= Number(numeric[1]))
}

function unsupported(table, version) {
  if (table.unsupported || !table.columns?.length || !column(table,'id'))
    return 'Expected an ordinary table with an id primary key, plain btrees and non-cascading foreign keys to id. Check triggers, generated expressions, constraints and RLS.'
  const bad = table.columns.filter(c => !supported(c, version))
  if (bad.length) return 'Check column types, names and defaults for ' + bad.map(c => JSON.stringify(c.name)).join(', ')
    + (version === 1 ? '. Use version 2 with explicit scopes for native enums and mixed-case fields.' : '.')
  if (table.columns.length > 200 || table.indexes?.length > 32 || table.references?.length > 16)
    return 'Use at most 200 columns, 32 secondary indexes and 16 foreign keys per table.'
}

// Fail before rotating the local connector. Core revalidates the contract
// independently because a deployment need not come from this CLI.
function validatePolicy(name, grants, source, version) {
  if (!object(grants) || Object.keys(grants).some(k => !['scope','owner','select','insert','update','delete','protectedRead','importOnly','provision'].includes(k))
      || ('delete' in grants && typeof grants.delete !== 'boolean'))
    throw new Error(name + ': only scope, owner, select, insert, update, delete, protectedRead, importOnly and provision belong in governance.json.')
  if ('protectedRead' in grants && (version !== 2 || typeof grants.protectedRead !== 'boolean'))
    throw new Error(name + ': protectedRead requires a boolean in a version 2 policy.')
  if (version === 1 && 'scope' in grants) throw new Error(name + ': set version to 2 in governance.json and specify a scope for every table.')
  if (version === 2 && !scopes.includes(grants.scope))
    throw new Error(name + ': choose scope user (UUID/text), mapped (linked integer), parent (private foreign key) or shared (read-only, omit owner).')
  const { scope = 'user', owner, select = [], insert = [], update = [] } = grants
  const fields = source.columns.filter(c => !systemClock(c))
  const key = fields.find(c => c.name === owner)
  if ('importOnly' in grants) {
    const names = grants.importOnly
    if (version !== 2 || !(scope === 'shared' || scope === 'mapped' && owner === 'id')
        || !Array.isArray(names) || new Set(names).size !== names.length || names.some(field =>
          field === 'id' || !fields.some(c=>c.name === field && c.required && c.default === null)
          || !Array.isArray(select) || select.includes(field)))
      throw new Error(name + ': importOnly requires unreadable, required fields without defaults on a read-only catalog or identity table.')
  }
  if (scope === 'shared' && 'owner' in grants)
    throw new Error(name + ': omit owner for a shared table.')
  if (scope === 'user' && (!key?.required || owner === 'id' || !['uuid','text'].includes(key.type)))
    throw new Error(name + ': confirm a non-null UUID or text row owner. Integer customer IDs require version 2 and scope mapped.')
  if (scope === 'mapped' && (!key?.required || !['integer','bigint'].includes(key.type)))
    throw new Error(name + ': mapped ownership requires a non-null integer or bigint owner.')
  if (scope === 'parent' && (!key?.required || owner === 'id' || !source.references?.some(r => r.column === owner)))
    throw new Error(name + ': parent ownership requires a non-null foreign key to a user or mapped table.')
  for (const list of [select, insert, update]) {
    if (!Array.isArray(list) || list.some(field => !fields.some(c => c.name === field)) || new Set(list).size !== list.length)
      throw new Error(name + ': use arrays of distinct existing column names for grants.')
  }
  if ((scope === 'shared' || owner === 'id') && (insert.length || update.length || grants.delete))
    throw new Error(name + ': shared tables and mapped identity rows are read-only.')
  if (grants.protectedRead && (insert.length || update.length || grants.delete))
    throw new Error(name + ': protectedRead requires a read-only table.')
  const visible = new Set(['id', owner, ...select])
  if ([...insert, ...update].some(field => field === 'id' || !visible.has(field)) || update.includes(owner) || update.includes('created_at'))
    throw new Error(name + ': writes require readable columns. The id, owner and created_at are immutable.')
  if (insert.length) {
    const missing = fields.filter(c => c.name !== 'id' && c.required && c.default === null && !insert.includes(c.name))
    if (missing.length) throw new Error(name + ': include the owner and all required columns in insert. Missing ' + missing.map(c => c.name).join(', '))
  }
  if ('provision' in grants) {
    const {provision, importOnly = []} = grants
    if (version !== 2 || !object(provision) || scope !== 'mapped' || owner !== 'id' || grants.protectedRead || source.references?.length)
      throw new Error(name + ': provision requires a version 2 mapped identity table owned by id without protectedRead or foreign keys.')
    for (const [field, value] of Object.entries(provision)) {
      const target = column(source,field)
      if (field === 'id' || target?.default !== null || target.allowedValues || !(select.includes(field) || importOnly.includes(field)))
        throw new Error(name + ': provision targets must be selected or importOnly fields without an id, default or list constraint.')
      const text = target.type === 'text' || target.type.startsWith('character varying')
      if (!(text && (value === 'email' || value === 'displayName' || value === 'disabled' && importOnly.includes(field))
          || value === 'now' && timestamp(target.type) || value === 'false' && target.type === 'boolean'))
        throw new Error(name + '.' + field + ': use email or displayName for text, disabled for importOnly text, now for timestamps or "false" for booleans.')
    }
    const missing = fields.filter(c => c.name !== 'id' && c.required && c.default === null && !Object.hasOwn(provision,c.name))
    if (missing.length) throw new Error(name + ': provision is missing required fields ' + missing.map(c => c.name).join(', '))
  }
}

function validateKeys(name, table, tables, profile) {
  const {owner, scope = 'user', indexes, references} = table
  if (profile && scope === 'mapped' && name !== profile &&
      !references.some(r => r.column === owner && r.table === profile))
    throw new Error(name + ': the mapped owner must reference ' + profile + '.id for automatic profiles.')
  for (const index of indexes) {
    if (index.unique && table.provision && !index.columns.some(k => k === 'id' || table.provision[k] === 'email'))
      throw new Error(name + ': unique profile keys must include id or a provisioned email.')
    if (index.unique && scope !== 'shared' && owner !== 'id' && !index.columns.includes(owner))
      throw new Error(name + ': unique keys must include the row owner.')
  }
  const seen = new Set()
  for (const ref of references) {
    const parent = tables[ref.table]
    if (!parent) throw new Error(name + ': the parent table must also be governed. Check ' + JSON.stringify(ref.table))
    const target = parent.scope ?? 'user'
    const owns = ref.column === owner
    if ((!table.protectedRead && parent.protectedRead) || (table.protectedRead && scope === 'parent' && owns && !parent.protectedRead))
      throw new Error(name + ': incompatible protectedRead settings for foreign key to ' + ref.table + '.')
    const compatible = owns
      ? (scope === 'parent' && ['user','mapped'].includes(target))
        || (scope === 'mapped' && target === 'mapped' && parent.owner === 'id')
      : target === 'shared' || (['user','mapped'].includes(scope) && scope === target && parent.owner !== 'id'
        && column(table,owner).type === column(parent,parent.owner).type)
    if (!compatible || ref.column === 'id' || seen.has(ref.column) || column(table,ref.column)?.type !== column(parent,'id').type)
      throw new Error(name + '.' + JSON.stringify(ref.column) + ': incompatible foreign key to ' + ref.table + '. Check types, scope and ownership.')
    seen.add(ref.column)
  }
}

export function initPolicy(project, app, schema = 'public', sourceDB, catalogOnly = false) {
  if (existsSync(join(project, 'manifest.json'))) throw new Error('Use either manifest.json or governance.json for the same project.')
  const tables = Object.create(null)
  for (const [name, source] of Object.entries(inspect(schema, sourceDB))) {
    if (history.has(name)) continue
    const reason = safe(name) ? unsupported(source,2) : 'Table names require lowercase letters, digits and underscores.'
    if (reason) {
      console.warn('Skipped ' + JSON.stringify(name) + '. ' + reason)
      continue
    }
    const owners = source.columns.filter(c => ['uuid','text'].includes(c.type) && c.required && /^(user|employee|owner)_id$/.test(c.name))
    const owner = owners.length === 1 ? owners[0].name : ''
    tables[name] = {scope: owner ? 'user' : '', owner, select: [], insert: [], update: [], delete: false}
    if (catalogOnly) {
      console.log(name, JSON.stringify(source))
      continue
    }
    console.log(name + '   ' + source.columns.map(c => c.name).join('  '))
    for (const ref of source.references ?? []) console.log('  ' + ref.column + ' → ' + JSON.stringify(ref.table) + '.id')
  }
  if (!Object.keys(tables).length) throw new Error('No supported tables. Use an ordinary table with a UUID or generated integer id primary key.')
  if (catalogOnly) return
  writeFileSync(join(project, file), JSON.stringify({version: 2, appId: app, schema, tables}, null, 2) + '\n', {flag: 'wx',mode:0o600})
  console.log('Review governance.json. Confirm each scope and owner, then list permitted columns. Only id and owner are implicit.')
  if (Object.values(tables).some(t => !t.scope))
    console.log('Choose user (UUID/text), mapped (linked integer), parent (private foreign key) or shared (read-only, omit owner). No scope is inferred for ambiguous tables.')
}

export function policy(project) {
  if (!existsSync(join(project, file))) return null
  if (existsSync(join(project, 'manifest.json'))) throw new Error('Use either manifest.json or governance.json.')
  const input = JSON.parse(readFileSync(join(project, file),'utf8'))
  if (!object(input) || !safe(input.appId) || !object(input.tables) || Object.keys(input).some(k => !['version','appId','schema','tables'].includes(k)))
    throw new Error('Invalid governance.json. Use goverun inspect to start a policy.')
  if ('version' in input && ![1,2].includes(input.version))
    throw new Error('Use version 1 or 2 in governance.json.')
  return input
}

export function snapshot(input, url, verbose = true) {
  const version = input.version ?? 1
  const found = inspect(input.schema ?? 'public', url)
  const tables = Object.create(null)
  const enums = new Map()
  for (const [name, grants] of Object.entries(input.tables)) {
    const source = found[name]
    if (!safe(name) || !Object.hasOwn(found,name) || !source.columns?.length)
      throw new Error('Missing governed table ' + JSON.stringify(name))
    const reason = unsupported(source,version)
    if (reason) throw new Error(name + ' requires review. ' + reason)
    validatePolicy(name, grants, source, version)
    for (const {type,enumName,enumValues} of source.columns) {
      if (type !== 'enum') continue
      const signature = JSON.stringify(enumValues)
      if (Object.hasOwn(input.tables,enumName) || (enums.has(enumName) && enums.get(enumName) !== signature))
        throw new Error(name + ': conflicting enum declaration ' + enumName)
      enums.set(enumName, signature)
    }
    const { indexes = [], references = [] } = source
    tables[name] = {...grants, columns: source.columns, indexes, references}
    if (verbose) console.log('Inspected ' + name + ' · ' + source.columns.length + ' columns · ' + (grants.scope ?? 'user'))
  }
  if (!Object.keys(tables).length || Object.keys(tables).length > 40) throw new Error('Choose 1 to 40 tables in governance.json.')
  if (enums.size > 64) throw new Error('Use at most 64 native enums in the governed schema.')
  const profiles = Object.keys(tables).filter(name => tables[name].provision)
  if (profiles.length > 1) throw new Error('Use provision on only one mapped identity table.')
  for (const [name, table] of Object.entries(tables)) validateKeys(name,table,tables,profiles[0])
  if (verbose && profiles.length) console.log('Automatic private profiles on first authorized use · ' + profiles[0])
  for (const name of Object.keys(found)) {
    if (!Object.hasOwn(tables,name) && !history.has(name))
      console.warn('Excluded from deployment ' + JSON.stringify(name))
  }
  return {version, tables}
}
