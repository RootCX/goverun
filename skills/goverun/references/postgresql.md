# PostgreSQL integration

Review every skipped or excluded table. Use ordinary tables with lowercase names and a single `id` key, either UUID or generated integer/bigint. Confirm the ORM accepts server-generated IDs. Version 2 preserves mixed-case columns and same-schema PostgreSQL enums with supported labels and optional literal defaults. Keep the exact case in ORM mappings. Review ordinary btrees and non-cascading single-column foreign keys to governed IDs. Explain incompatible defaults, checks, triggers, cascade rules or unsupported ownership. Never remove source constraints to pass inspection.

Edit `governance.json` using real application behavior. Running `goverun inspect` again rechecks without overwriting. If inspection is unavailable, label any inferred policy a draft and identify what remains unverified. A new draft has no write grants. An ambiguous scope stays blank and blocks deployment. Never guess public access from the absence of an owner.

## Scope every table

A missing policy version means the original version 1 UUID/text owner model. Preserve existing version 1 policies unless a migration is intended. Version 2 requires a scope on every table. For example, a small shop with a shared catalog and private orders could start here.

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
| `mapped` | A non-null integer or bigint such as `customer_id` matches a trusted, app-specific identity link. The same mapping applies across the app. A customer table owned by its own `id` is read-only. |
| `shared` | Omit `owner`. Authorized readers see the same catalog. App writes are forbidden. |
| `parent` | The non-null owner field is a foreign key to a `mapped` or `user` table. Visibility follows that parent and requires parent read permission. Other foreign keys on the child may point to shared rows. |

- Keep IDs and owners immutable. The SQL projection includes these automatically. List every additional readable field in `select`. Explicitly grant `insert` with the owner and required fields, `update` for mutable fields and `delete: true` only when justified. Writes require readable fields. Keep passwords and other sensitive fields out of projections. Review ORM queries, lazy loads, inserts and `RETURNING` clauses using synthetic data. Prefer explicit fields over `SELECT *`. Watch Prisma timestamps, Hibernate generated keys and pgx prepared statements with transaction pooling.
- Unique keys must include the owner except on shared catalogs and mapped identity tables owned by `id`. Foreign keys between ordinary private tables require compatible ownership and matching SQL types. The mapped owner may reference a mapped identity row. Do not duplicate catalogs per user or invent ownership. A customer's app cannot administer the shared catalog or view every order through this policy.
- Optional `protectedRead: true` reserves a read-only table for approved Core access. The pooled SQL role loses even `id` access. Check the tenant's approved destination and operation before using this mode. An ordinary table cannot reference a protected one. A protected child with parent scope requires a protected parent. Protection cannot be downgraded by redeploying.
- For an authorized Core action, the user signs into Core and runs `goverun action NAME --app APP --server URL --record ID --request-id UUID`. Only Core selects the approved fields and destination. Treat any requested transfer as an external action requiring explicit authorization. Never pass a Core login token to an app, forward an action response into a shared log, or retry an uncertain transfer. Check the audit trail with the same request ID.

Keep quoted identifiers, enum types and table names intact. In the governed runtime the namespace is the value of `GOVERUN_APP` even if the development schema is `public`. Qualify ORM tables and named types with a validated identifier. Keep driver startup SQL compatible with a transaction pool. For example, disable automatic ping in GORM and defer connection acquisition in other ORMs. The pgx default uses a statement cache. Use its exec mode if required. Test real requests when deployment is authorized.

## Bind each request

Use the injected `DATABASE_URL` and app schema from `GOVERUN_APP`. Take `X-Goverun-Ticket` from trusted browser ingress or `X-RootCX-Ticket` from native pooled ingress. Reject missing tickets. Exempt only static files and probes that never read protected data.

1. Open a READ COMMITTED transaction. Before any business query execute `SELECT pooled.bind($1)` with the ticket as a bound driver parameter. Retrieve the user with `SELECT current_setting('rootcx.user_id')::uuid`. For mapped data run `SELECT rootcx_system.orm_customer_id($1)` with the injected app ID on this same connection. A null result means no private customer access. Deny private operations and keep any authorized shared catalog available. Never derive ownership from a form, client header, email match, selector or fallback customer.
2. Keep the principal and ORM session request-local through lazy loads and rendering. Commit once before sending the response. Roll back failures, release the connection, and never cache tickets, retry consumed tickets or reuse protected results across users. Map PostgreSQL `42501` to sanitized HTTP 403 responses. A denied read can be empty, and a denied update or delete may affect zero rows.
3. Keep the Core's origin check for browser submissions. If a form sends a null origin, test `<meta name="referrer" content="same-origin">`. Review background jobs and delegated actions separately. Never forward a browser ticket to a worker.
