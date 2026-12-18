import { SQL } from "bun"

type Field = { name: string; type: string; owner?: boolean; sensitive?: boolean }
export type Entity = { entityName: string; fields: Field[] }
export type Projection = { entity: string; scope?: "user" | "mapped" | "parent" | "shared"; owner?: string; protectedRead?: boolean; select: string[]; insert: string[]; update: string[]; delete: boolean }
export type Contract = { appId: string; name?: string; version?: string; dataContract: Entity[]; revision?: string; collections?: Projection[] }
export type Tables = Record<string, Omit<Projection, "entity">>
export type Mode = "viewer" | "editor" | "editor-delete" | "none"

export function permissions(app: string, entities: string[], mode: Mode, tables?: Tables) {
  if (mode === "none") return []
  const keys: string[] = []
  for (const entity of entities) {
    const table = tables?.[entity]
    if (tables && !table) throw new Error("Missing active table policy.")
    const prefix = `app:${app}:${entity}.`
    if (table?.scope === "shared") {
      keys.push(prefix + "read")
      continue
    }
    keys.push(prefix + "read.own")
    if (mode === "viewer" || table?.owner === "id") continue
    if (!table || table.insert.length) keys.push(prefix + "create.own")
    if (!table || table.update.length) keys.push(prefix + "update.own")
    if (mode === "editor-delete" && table?.delete) keys.push(prefix + "delete.own")
  }
  if (mode === "editor-delete" && !keys.some(k => k.endsWith(".delete.own")))
    throw new Error("Enable delete on a private table in governance.json before granting editor-delete.")
  return keys
}

function identifier(value: string, field = false) {
  const pattern = field ? /^[A-Za-z][A-Za-z0-9_]{0,62}$/ : /^[a-z][a-z0-9_]{0,62}$/
  if (typeof value !== "string" || !pattern.test(value)) throw new Error("Invalid SQL identifier.")
  return '"' + value + '"'
}

export function parseContract(app: string, raw: string): Contract {
  const input = JSON.parse(raw || "{}")
  if (input.appId && input.appId !== app) throw new Error("The contract appId must match the directory name.")
  if (Object.keys(input).some((key) => !["appId","name","version","dataContract"].includes(key)))
    throw new Error("Local web manifests support appId, name, version and dataContract.")
  const dataContract: Entity[] = input.dataContract ?? []
  for (const entity of dataContract) {
    identifier(entity.entityName)
    const owners = entity.fields.filter((f) => f.owner)
    if (owners.length !== 1 || owners[0].type !== "uuid" || owners[0].sensitive)
      throw new Error(`${entity.entityName} needs one non-sensitive UUID owner field.`)
    for (const field of entity.fields) identifier(field.name)
  }
  return { appId: app, name: input.name ?? app, version: input.version ?? "1.0.0", dataContract }
}

function projection(app: string, role: string, entity: Entity, approved?: Projection) {
  const table = identifier(app) + "." + identifier(entity.entityName)
  const fields = entity.fields.filter(
    (f) => !f.sensitive && !["id", "created_at", "updated_at"].includes(f.name),
  )
  if (approved && (approved.protectedRead || approved.scope === "shared" || approved.owner === "id") &&
      (approved.insert.length || approved.update.length || approved.delete)) throw new Error("Expected a read-only projection.")
  if (approved?.protectedRead) return `
    DROP POLICY IF EXISTS goverun_ticket ON ${table};
    CREATE POLICY goverun_ticket ON ${table} AS RESTRICTIVE TO ${role} USING (false) WITH CHECK (false);
  `
  const names = (items: string[]) => items.map(name => identifier(name, Boolean(approved?.scope))).join(",")
  const columns = fields.map((f) => f.name)
  const selected = names(approved?.select ?? ["id", ...columns])
  const inserted = names(approved?.insert ?? columns)
  const editable = names(approved?.update ?? fields.filter((f) => !f.owner).map((f) => f.name))
  return `
    DO $$ BEGIN IF NOT EXISTS (
      SELECT FROM pg_class WHERE oid='${table}'::regclass AND relrowsecurity AND relforcerowsecurity AND EXISTS
        (SELECT FROM pg_policy WHERE polrelid=pg_class.oid AND polpermissive)
    ) THEN RAISE EXCEPTION 'Core row policies missing'; END IF; END $$;
    DROP POLICY IF EXISTS goverun_ticket ON ${table};
    CREATE POLICY goverun_ticket ON ${table} AS RESTRICTIVE TO ${role}
      USING ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL)
      WITH CHECK ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL);
    GRANT SELECT (${selected}) ON ${table} TO ${role};
    ${inserted ? `GRANT INSERT (${inserted}) ON ${table} TO ${role};` : ""}
    ${approved?.delete ? `GRANT DELETE ON ${table} TO ${role};` : ""}
    ${editable ? `GRANT UPDATE (${editable}) ON ${table} TO ${role};` : ""}
  `
}

export async function provision(db: SQL, contract: Contract, secret: string) {
  const { appId: app, dataContract } = contract
  if (!dataContract.length) {
    await db`INSERT INTO pooled.workloads(installation,address)
      SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id=${app} AND active
      ON CONFLICT(installation) DO NOTHING`
    return
  }
  if (!/^[0-9a-f]{64}$/.test(secret)) throw new Error("Invalid connector credential.")
  const role = identifier("pool_" + app)
  const revision = contract.revision
  if (revision && !/^[0-9a-f-]{36}$/.test(revision)) throw new Error("Invalid revision.")
  const grants = dataContract.map((entity) => {
    const approved = contract.collections?.find((item) => item.entity === entity.entityName)
    if (revision && !approved) throw new Error("Missing approved projection.")
    return projection(app, role, entity, approved)
  }).join("\n")
  // Strip previous column privileges before any change in the projection.
  await db.begin(async (tx) => {
    await tx
      .unsafe(
        `
      DO $$ BEGIN
        IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='pool_${app}') THEN
          CREATE ROLE ${role} NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT;
          COMMENT ON ROLE ${role} IS 'Goverun local app';
        ELSIF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='pool_${app}' AND NOT rolsuper
          AND NOT (rolbypassrls OR rolinherit OR rolcreaterole OR rolcreatedb OR rolreplication)
          AND NOT EXISTS (SELECT FROM pg_auth_members m WHERE m.member=pg_roles.oid OR m.roleid=pg_roles.oid)
          AND shobj_description(oid,'pg_authid')='Goverun local app')
        THEN RAISE EXCEPTION 'Unmanaged database role'; END IF;
      END $$;
      ALTER ROLE ${role} LOGIN PASSWORD '${secret}' CONNECTION LIMIT 8;
      ALTER ROLE ${role} SET statement_timeout='15s';
      ALTER ROLE ${role} SET idle_in_transaction_session_timeout='15s';
      GRANT USAGE ON SCHEMA pooled,rootcx_system${dataContract.length ? "," + identifier(app) : ""} TO ${role};
      GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),pooled.target(),rootcx_system.check_access(text),
        rootcx_system.check_cross_app_access(text),rootcx_system.check_publication_access(text),
        rootcx_system.check_approved_action_access(text) TO ${role};
      DO $$ DECLARE tab record; BEGIN FOR tab IN SELECT c.oid::regclass rel,
        string_agg(quote_ident(a.attname),',') cols FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        JOIN pg_attribute a ON c.oid=a.attrelid AND a.attnum>0 AND NOT a.attisdropped
        WHERE n.nspname='${app}' AND c.relkind IN ('r','p') GROUP BY c.oid LOOP
        EXECUTE format('REVOKE ALL PRIVILEGES (%s) ON %s FROM ${role}',tab.cols,tab.rel);
        EXECUTE format('REVOKE ALL PRIVILEGES ON %s FROM ${role}',tab.rel);
      END LOOP; END $$;
      ${grants}
      ${revision ? `GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text),rootcx_system.orm_customer_id(text) TO ${role};
      DO $$ BEGIN
        UPDATE rootcx_system.orm_contracts SET enabled=true WHERE app_id='${app}' AND revision='${revision}';
        IF NOT FOUND THEN RAISE EXCEPTION 'Stale revision'; END IF;
      END $$;` : ""}
      INSERT INTO pooled.workloads(installation,address)
        SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id='${app}' AND active
        ON CONFLICT(installation) DO NOTHING;
    `,
      )
      .simple()
  })
}

export async function webAudit(db: SQL, app: string) {
  const revisions = await db`SELECT r.applied_at, r.id, r.plan, r.actor, r.reviewer, r.executor,
      coalesce(c.enabled,false) AS active FROM rootcx_system.orm_revisions r
      LEFT JOIN rootcx_system.orm_contracts c ON c.revision=r.id
      WHERE r.app_id=${app} ORDER BY applied_at DESC LIMIT 10`
  for (const rev of revisions) console.log("Schema",JSON.stringify(rev))
  const rows = await db`SELECT a.started_at, u.email, a.verb, a.status, a.outcome, a.trace
    FROM pooled.http_audit a LEFT JOIN rootcx_system.users u ON a.actor=u.id
    WHERE a.route='web' AND a.source_app=${app}
    ORDER BY a.started_at DESC LIMIT 20`
  for (const row of rows)
    console.log(
      new Date(row.started_at).toISOString(),
      row.email ?? "anonymous",
      row.verb,
      row.status ?? "-",
      row.outcome ?? "open",
      row.trace,
    )
}
