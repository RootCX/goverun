---
name: goverun
description: Prepare an existing or new HTTP app, internal tool or agent for goverun deploy. Connect its own PostgreSQL ORM, map trusted identities, and verify permissions, delegation and audit in the existing language and framework.
---

# Goverun

Prepare the actual project in place. Keep its ORM, models, migrations, framework and business rules. Leave unrelated edits intact. Do not generate a shell wrapper, a second application, a language adapter or a duplicate schema. The developer should be able to run `goverun deploy` in the project root.

## Choose a workflow

- Inspect the entrypoint, container, authentication, connection pool, migrations and access checks. Check `goverun --version` and `goverun --help` against the target Core. Version 2 policies require matching Goverun 0.3 tooling. If needed, use the matching checkout via `node /path/to/goverun/cli/bin.mjs`.
- Local prerequisites are Node.js 22+, Bash, OpenSSL, Docker Compose 2.33.1+ and free ports 9100 and 9101. Schema inspection needs `psql`. Bare `goverun deploy` starts local Compose. Only deploy when requested. A tenant has a separate review process. Preparing code does not authorize publishing, changing shared permissions, moving data or provisioning identities.
- For a new project in a requested stack, use that stack's normal tooling. For the built-in Next.js starter, `goverun create tasks` only creates files and `goverun init tasks` also deploys. Preserve existing manifest apps. Never combine `manifest.json` and `governance.json` or silently convert one to the other.
- The Dockerfile must serve HTTP on `0.0.0.0:8080`. Keep credentials, backups, fixtures, local environments and generated state out of the build context with `.dockerignore`. For an HTTP-only app, use the ingress-provided `X-Goverun-User` and `X-Goverun-Email`. A Dockerfile alone supplies no governed database. Isolate standalone development auth from the governed runtime. Never let a missing ticket activate demo or password login.

## Inspect PostgreSQL

1. Use a migrated development database. Run development migrations only where authorized. Disable startup DDL, auto-seeding and schema synchronization in Goverun. Set `GOVERUN_DEV_DATABASE_URL` outside the project. Never print secrets. For numeric loopback hosts, `goverun inspect --link` remembers the URL including its password in a private user file outside the project. For other hosts or CI, use `goverun inspect` with the environment variable. Remote deployments always use the variable. Use `--schema NAME` for another source schema than `public`, and `--app ID` to override the directory name. Use lowercase letters, digits and underscores, starting with a letter. The CLI normalizes hyphens in app names.
2. Review every skipped or excluded table. Use ordinary tables with lowercase names and a single `id` key, either UUID or generated integer/bigint. Confirm the ORM accepts server-generated IDs. Version 2 preserves mixed-case columns and same-schema PostgreSQL enums with supported labels and optional literal defaults. Keep the exact case in ORM mappings. Review ordinary btrees and non-cascading single-column foreign keys to governed IDs. Explain incompatible defaults, checks, triggers, cascade rules or unsupported ownership. Never remove source constraints to pass inspection.
3. Edit `governance.json` using real application behavior. Running `goverun inspect` again rechecks without overwriting. If inspection is unavailable, label any inferred policy a draft and identify what remains unverified. A new draft has no write grants. An ambiguous scope stays blank and blocks deployment. Never guess public access from the absence of an owner.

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

## Bind each request

Use the injected `DATABASE_URL` and app schema from `GOVERUN_APP`. Take `X-Goverun-Ticket` from trusted browser ingress or `X-RootCX-Ticket` from native pooled ingress. Reject missing tickets. Exempt only static files and probes that never read protected data.

1. Open a READ COMMITTED transaction. Before any business query execute `SELECT pooled.bind($1)` with the ticket as a bound driver parameter. Retrieve the user with `SELECT current_setting('rootcx.user_id')::uuid`. For mapped data run `SELECT rootcx_system.orm_customer_id($1)` with the injected app ID on this same connection. A null result means no private customer access. Deny private operations and keep any authorized shared catalog available. Never derive ownership from a form, client header, email match, selector or fallback customer.
2. Keep the principal and ORM session request-local through lazy loads and rendering. Commit once before sending the response. Roll back failures, release the connection, and never cache tickets, retry consumed tickets or reuse protected results across users. Map PostgreSQL `42501` to sanitized HTTP 403 responses. A denied read can be empty, and a denied update or delete may affect zero rows.
3. Keep the Core's origin check for browser submissions. If a form sends a null origin, test `<meta name="referrer" content="same-origin">`. Review background jobs and delegated actions separately. Never forward a browser ticket to a worker.

## Prove the integration

- When local deployment is requested, run `goverun deploy`. Verify the intended tables were inspected. No development rows or migration scripts are transferred. For a disposable tenant, `goverun seed --app shop FILE` inserts synthetic fixtures for one shared or mapped identity table. Use a JSON object such as `{"table":"products","rows":[{"id":1,"name":"Notebook","price":10}]}` with 1 to 500 rows up to 1 MiB. Include explicit IDs, all required values and only selected fields. Keep fixtures outside the build. Never use real data for local testing.
- Grant a fictional test user access with `goverun access shop editor paul`. If this app uses integer owners, the local operator can run `goverun link-user --app shop paul 42` for fictional customer 42. Sign in with `goverun login shop paul`. Keep login URLs private. Linking an identity does not create its customer row. If a reviewed policy expands, use `goverun access` again to grant new local editor rights only when requested. Test another customer, a missing mapping, read-only `viewer`, an allowed write, denied writes, and revocation via `goverun unlink-user --app shop paul 42` and `goverun access shop none paul`. Editor excludes deletion. Use `editor-delete` only for intentional deletion tests on private tables with an explicit delete grant.
- Verify unfiltered private reads, parent visibility, shared reads, unbound queries, transaction rollback and committed changes via `goverun audit shop`. Use disposable tests and remove test endpoints from shipped apps. State exactly what was tested. Application code can still see data it legitimately receives.
- For a company app, sign in with `goverun login --server URL` and use `goverun login shop --server URL` with the same trusted Core address. The second command uses the signed-in account. Keep the one-time link private and open it within 90 seconds. Never use a local test identity on a company tenant.
- An authorized auditor with `admin:audit.read` can run `goverun audit --server URL --app shop [--trace UUID]`. This returns up to 100 events oldest first, including direct child traces in the same app. Continue with the printed `--after ID`. Correlate a decision, response and committed writes by trace. For actions, `details.request_id` is the caller's request ID, distinct from the Core trace. Keep identifiers private.
- In a company tenant, an independent identity administrator with `admin:workloads.identities:shop` must verify the association against a trusted source. Use `goverun link-user --app shop --server URL --plan HASH USER_UUID CUSTOMER_ID` or `unlink-user` with the active reviewed plan hash and exact pair. Never store identity mappings or credentials in policy files.
- Existing row transfers require independent review of the batch commitment proposed with `deploy --adoption FILE` and a separate authorized `goverun import DEPLOYMENT_ID FILE --app shop --server URL` with the exact same bytes. Only shared catalogs, mapped identity tables owned by `id`, and insertable `user` or `mapped` tables qualify. For private mapped rows, include the owner in `insert` and supply a positive JSON integer such as `"customer_id":42` linked in Core before import. Parent-scoped imports are forbidden. Never put real batches in chat, source control, tests or container images.
