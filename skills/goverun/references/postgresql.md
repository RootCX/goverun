# PostgreSQL integration

Review every skipped or excluded table. Use ordinary tables with lowercase names and a single `id` key, either UUID or generated integer/bigint. Confirm the ORM accepts server-generated IDs. Version 2 preserves mixed-case columns and same-schema PostgreSQL enums with supported labels and optional literal defaults. Keep the exact case in ORM mappings. Review ordinary btrees and non-cascading single-column foreign keys to governed IDs. Explain incompatible defaults, checks, triggers, cascade rules or unsupported ownership. Never remove source constraints to pass inspection.

Edit `governance.json` using real application behavior. Running `goverun inspect` again rechecks without overwriting. If inspection is unavailable, label any inferred policy a draft and identify what remains unverified. A new draft has no write grants. An ambiguous scope stays blank and blocks deployment. Never guess public access from the absence of an owner.

## Preserve the existing schema

- Inspect the development database again even if an earlier draft lists blockers. Use version 2 for the features below. Keep the ORM’s mappings and constraints. Only update stale notes after verification.
- Goverun recognizes simple PostgreSQL `CHECK (status IN (...))` lists on text and varchar fields. Inspection derives the labels from the database. Do not copy SQL or labels into the policy. Stop on unsupported expressions.
- For `created_at` or `updated_at` timestamps without a database default, check the ORM's actual writes. On a writable table include each in `select` and `insert` when needed. Keep the existing nullability. Only `updated_at` can appear in `update`. Make sure the ORM leaves creation time and ownership unchanged on updates. Leave server timestamps with `DEFAULT now()` out of grants. Goverun records audit time independently.
- On a read-only mapped identity table owned by `id` or a shared catalog, use `importOnly` for required fields without defaults that the app must never read. For example, a legacy identity table may need `{"scope":"mapped","owner":"id","select":["name"],"importOnly":["password_hash","created_at"]}`. Keep these fields out of ORM projections and write grants. An app that needs to read a credential cannot use this path. Never expose an import-only field in a later revision.

When converting a PostgreSQL connection URL, preserve encoded components and connection options. A startup check can supply a username without a password. Do not require a password in the URL or invent a fallback. Keep credentials out of logs.

## Automatic private profiles

For a first deployment of a new or existing app with an empty governed database, use `provision` when each authorized person should start with a new private profile. Keep the project's ORM. In governed mode, remove signup and use the ID from `rootcx_system.orm_customer_id($1)` after binding each request. Never insert the profile in application code. For a schema with generated integer IDs and `orders.customer_id` referencing `users.id`, a policy could be

```json
{
  "version": 2,
  "appId": "shop",
  "tables": {
    "users": {
      "scope": "mapped",
      "owner": "id",
      "select": ["email", "full_name"],
      "importOnly": ["password_hash", "created_at"],
      "provision": {
        "email": "email",
        "full_name": "displayName",
        "password_hash": "disabled",
        "created_at": "now"
      }
    },
    "orders": {"scope":"mapped","owner":"customer_id","select":["status"],"insert":["customer_id","status"]}
  }
}
```

- Only one read-only `mapped` table owned by its generated integer or bigint `id` can carry `provision`. It must have no outgoing foreign keys or protected reads. Each other `mapped` owner must directly reference this profile's `id`. Keep nested rows under `parent` where appropriate.
- Map every required column without a default except `id`. Use exact column names from inspection. A target must be in `select` or `importOnly`, with no default or value list. Omit optional fields unless needed. Every unique profile index must include the generated ID or a field initialized from the account email. Use `"provision": {}` if all other required fields have defaults.
- Values are fixed JSON strings. `"email"` supplies the Goverun account email. `"displayName"` uses the account display name, falling back to the email's local part. Both require text or varchar. `"disabled"` writes the marker `!` only to hidden `importOnly` text or varchar. Disable all local login and credential recovery paths in governed mode. The marker alone cannot disable authentication. `"now"` initializes a timestamp and `"false"` initializes a boolean. Never invent business values, grant roles, truncate identity data or inject SQL.
- Keep manual mapping when historical customer records, a specific approved account or unsupported required values are essential. Never infer a link from an email match. Automatic profiles exclude mapped samples and imports. The provisioning policy cannot change on redeploy. Verify on a fresh trial without `--sample` and choose a real private route, for example `--probe /account`.

## Scope every table

A missing policy version means the original version 1 UUID/text owner model. Preserve existing version 1 policies unless a migration is intended. Version 2 requires a scope on every table. The following shop keeps a shared catalog and uses **manual links** to existing customers.

```json
{
  "version": 2,
  "appId": "shop",
  "schema": "public",
  "tables": {
    "products": {"scope":"shared","select":["name","price"]},
    "users": {"scope":"mapped","owner":"id","select":["name"]},
    "orders": {"scope":"mapped","owner":"customer_id","select":["status"],"insert":["customer_id","status"]},
    "items": {"scope":"parent","owner":"order_id","select":["product_id","quantity"],"insert":["order_id","product_id","quantity"]}
  }
}
```

| Scope | Enforcement |
| --- | --- |
| `user` | A non-null UUID or text column stores the canonical Goverun user UUID. |
| `mapped` | A non-null integer or bigint such as `customer_id` matches an app-specific identity link. Goverun creates the link with `provision` or an administrator verifies it manually. The same mapping applies across the app. A customer table owned by its own `id` is read-only. |
| `shared` | Omit `owner`. Authorized readers see the same catalog. App writes are forbidden. |
| `parent` | The non-null owner field is a foreign key to a `mapped` or `user` table. Visibility follows that parent and requires parent read permission. Other foreign keys on the child may point to shared rows. |

- Keep IDs and owners immutable. The SQL projection includes these automatically. List every additional readable field in `select`. Explicitly grant `insert` with the owner and required fields, `update` for mutable fields and `delete: true` only when justified. Writes require readable fields. Keep passwords and other sensitive fields out of projections. Review ORM queries, lazy loads, inserts and `RETURNING` clauses using synthetic data. Prefer explicit fields over `SELECT *`. Watch Prisma timestamps, Hibernate generated keys and pgx prepared statements with transaction pooling.
- Unique keys must include the owner except on shared catalogs and mapped identity tables owned by `id`. Foreign keys between ordinary private tables require compatible ownership and matching SQL types. The mapped owner may reference a mapped identity row. Do not duplicate catalogs per user or invent ownership. A customer's app cannot administer the shared catalog or view every order through this policy.
- Optional `protectedRead: true` reserves a read-only table for approved Core access. The pooled SQL role loses even `id` access. Check the tenant's approved destination and operation before using this mode. An ordinary table cannot reference a protected one. A protected child with parent scope requires a protected parent. Protection cannot be downgraded by redeploying.
- For an authorized Core action, the user signs into Core and runs `goverun action NAME --app APP --server URL --record ID --request-id UUID`. Only Core selects the approved fields and destination. Treat any requested transfer as an external action requiring explicit authorization. Never pass a Core login token to an app, forward an action response into a shared log, or retry an uncertain transfer. Check the audit trail with the same request ID.

Keep quoted identifiers, enum types and table names intact. In the governed runtime the namespace is the value of `GOVERUN_APP` even if the development schema is `public`. Qualify ORM tables and named types with a validated identifier. Keep driver startup SQL compatible with a transaction pool. For example, disable automatic ping in GORM and defer connection acquisition in other ORMs. The pgx default uses a statement cache. Use its exec mode if required. Test real requests when deployment is authorized.

## Bind once per transaction

Use the injected `DATABASE_URL` and app schema from `GOVERUN_APP`. A ticket authorizes a single transaction. Make the outermost protected operation responsible for its lifetime. Choose the framework's transaction hook or wrap the protected handler in the ORM's unit of work. Keep the adapter local to the app. No Goverun SDK or custom driver is required.

1. Accept `X-Goverun-Ticket` from trusted browser ingress or `X-RootCX-Ticket` from native pooled ingress. Browser ingress sends the same ticket under both names. Treat matching aliases as one value. Reject missing or conflicting values before protected work. Exempt only static files and probes that never read protected data.
2. Open one READ COMMITTED transaction. On its actual ORM connection execute `SELECT pooled.bind($1)` exactly once with the ticket as a bound parameter, before any business SQL. Never bind a separate connection. Read `SELECT current_setting('rootcx.user_id')::uuid` and, for mapped data, `SELECT rootcx_system.orm_customer_id($1)` with the injected app ID on that connection. A null mapping denies private operations. Preserve authorized shared access. Never infer ownership from a selector, form, client header, email or default account.
3. Put the resolved values in an immutable principal for this transaction. Use the existing authentication interface. Reading the user or ID is a pure lookup. Nested calls and savepoints join the same transaction. Never use a connection flag, process cache or request-wide “already bound” flag. A new transaction needs a fresh trusted ticket. Reject independent transactions or automatic retries that would replay this ticket.
4. Keep lazy loads and rendering inside the scope. Commit once before sending success. Roll back on exceptions, cancellation or a handled failure response. Clear the principal and release the ORM session on every exit. Keep tickets out of logs, responses, caches and background work. Map PostgreSQL `42501` to a sanitized HTTP 403. A denied read can be empty, and a denied update or delete may affect zero rows.
5. Keep the Core's origin check for browser submissions. If a form sends a null origin, test `<meta name="referrer" content="same-origin">`. Review background jobs and delegated actions separately.

## Test the adapter

Add a regression test in the app's test suite. Exercise the real adapter with the stack's transaction manager. Observe SQL calls at the driver or test database boundary. Count actual executions, including a second execution of the same prepared statement. Use an execution hook or increment a test-only counter inside the database function double. Counting prepared SQL strings or successful responses misses repeats. Never record ticket values. Do not mock the adapter, add production counters or expose diagnostic routes.

- In one protected transaction read the current user twice, including from a nested call. Assert the same non-null ID, no SQL from the accessors, exactly one bind before business SQL and one connection through commit.
- Force rollback after binding. Reuse the connection for another identity with a fresh ticket. Assert one new bind, a different principal and no stale identity. Verify missing or rejected tickets cannot reach the handler.
- Prove the test can fail. In a disposable test copy or test fixture execute the bind twice within one transaction, reusing the prepared statement where possible. Confirm that the regression detects the second execution. Leave the app with exactly one bind and rerun its tests.
- Run the live trial separately. If the stack cannot keep protected work on the bound transaction or the checks fail, explain the gap and withhold verification.
