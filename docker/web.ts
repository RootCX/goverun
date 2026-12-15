import { SQL } from "bun"

type Field = { name: string; type: string; owner?: boolean; sensitive?: boolean }
export type Entity = { entityName: string; fields: Field[] }
type Contract = { appId: string; name: string; version: string; dataContract: Entity[] }

function identifier(value: string) {
  if (!/^[a-z][a-z0-9_]{0,62}$/.test(value)) throw new Error("Invalid SQL identifier.")
  return '"' + value + '"'
}

export function parseContract(app: string, raw: string): Contract {
  const input = JSON.parse(raw || "{}")
  if (input.appId && input.appId !== app) throw new Error("The contract appId must match the directory name.")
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

function projection(app: string, role: string, entity: Entity) {
  const table = identifier(app) + "." + identifier(entity.entityName)
  const fields = entity.fields.filter(
    (f) => !f.sensitive && !["id", "created_at", "updated_at"].includes(f.name),
  )
  const columns = fields.map((f) => identifier(f.name)).join(",")
  const editable = fields
    .filter((f) => !f.owner)
    .map((f) => identifier(f.name))
    .join(",")
  return `
    DO $$ BEGIN IF NOT EXISTS (
      SELECT FROM pg_class WHERE oid='${table}'::regclass AND relrowsecurity AND relforcerowsecurity AND EXISTS
        (SELECT FROM pg_policy WHERE polrelid=pg_class.oid AND polpermissive)
    ) THEN RAISE EXCEPTION 'Core row policies missing'; END IF; END $$;
    DROP POLICY IF EXISTS goverun_ticket ON ${table};
    CREATE POLICY goverun_ticket ON ${table} AS RESTRICTIVE TO ${role}
      USING ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL)
      WITH CHECK ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL);
    GRANT SELECT (id,${columns}), INSERT (${columns}) ON ${table} TO ${role};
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
  const grants = dataContract.map((entity) => projection(app, role, entity)).join("\n")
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
          AND NOT rolbypassrls AND NOT rolinherit AND shobj_description(oid,'pg_authid')='Goverun local app')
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
      INSERT INTO pooled.workloads(installation,address)
        SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id='${app}' AND active
        ON CONFLICT(installation) DO NOTHING;
    `,
      )
      .simple()
  })
}

export async function webAudit(db: SQL, app: string) {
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
