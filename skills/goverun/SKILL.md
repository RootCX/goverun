---
name: goverun
description: Adapt an existing HTTP app, internal tool, or agent to Goverun. Use when preparing a project for goverun deploy, connecting its ORM to governed PostgreSQL, or validating per-user access and audit. Preserve the app’s language and framework.
---

# Goverun

Prepare the actual project in place. The developer should be able to run `goverun deploy` in its root. Make the smallest reviewable changes. Leave unrelated edits intact. Do not generate a shell wrapper, a second application, a language adapter or a duplicate database schema.

## Establish the target

- Inspect the project's entrypoint, container, authentication, connection pool, migrations and existing access checks. Read `goverun --help` to verify the installed CLI. For schema import use matching CLI and Core versions with `inspect`. Report a version mismatch rather than substituting an unrelated published version.
- Bare `goverun deploy` runs local Compose. Only deploy when requested. A company tenant uses its own approval flow. Preparing an app does not authorize publication, remote deployment or changes to shared permissions.
- Keep the Dockerfile listening on 0.0.0.0:8080. Exclude credentials, local environments, test identities and generated state from the image. Keep the existing standalone dev workflow separate from the governed runtime. Never let a missing ticket trigger demo authentication.
- For HTTP-only apps, use the authenticated user supplied by the Core. No SQL setup is necessary. For an existing manifest, preserve it until a deliberate migration is requested. Never combine manifest.json and governance.json.

## Connect an existing PostgreSQL ORM

1. Use the existing migrated **development** database. Apply development migrations only where authorized. Never run DDL at app startup in Goverun. Never copy employee data as part of deployment. An UPDATE in a development migration has no tenant effect. Escalate data transfer to the company’s independent reviewer and importer. Never attach a real data batch to an image, chat, source tree or test. A Dockerfile alone deploys an HTTP-only app. For an unconfigured ORM project, use `goverun inspect` with `GOVERUN_DEV_DATABASE_URL` from the developer environment. The default source schema is public. Directory names use lowercase letters, digits and underscores, with hyphens normalized to underscores. Use --app for another ID. For a requested one-command local workflow, `goverun inspect --link` remembers a loopback development URL, including its password, in a private user file outside the project. Do not print secrets. In CI supply the environment variable directly.
2. Review every skipped table. Use ordinary tables, a database-generated id (UUID, integer or bigint) and a non-null UUID owner or text storing a canonical user UUID. Confirm the application can accept server-generated IDs. Plain btrees are supported. Unique keys include the owner. A simple foreign key to a governed id is strengthened to a same-owner relationship. Reject incompatible relationships, cascading deletes, private expressions, custom defaults and triggers. Never drop constraints or indexes from a source database to pass inspection. Stop and explain incompatible semantics.
3. Review governance.json against real operations. Confirm the ownership rule from the existing code or ask if ambiguous. List only readable, insertable and mutable fields. Include the owner on insert, exclude it from update, and opt into delete only where justified. The policy contains permissions. The ORM remains the source of column definitions. Keep credentials and schema snapshots out of the policy. Inspect actual ORM reads, inserts and RETURNING lists with synthetic development data. Prisma can supply timestamps even when the database has a default. Hibernate with JDBC generated keys may request every field. Prefer explicit projections and use hibernate.jdbc.use_get_generated_keys=false when needed. For pgx use default_query_exec_mode=exec with transaction pooling. Keep private fields private even if an ORM initially requests them.
4. Use the injected `DATABASE_URL` and the schema named by `GOVERUN_APP`. For browser requests take `X-Goverun-Ticket` from the trusted ingress. The native pooled API uses `X-RootCX-Ticket`. Reject missing tickets. Exclude static files and probes only when they never read protected data.
5. Open a READ COMMITTED transaction. Before any business query run `SELECT pooled.bind($1)` using the driver's bound parameter syntax. Obtain the owner from `SELECT current_setting('rootcx.user_id')::uuid` on this same connection. Never take the owner from a form, a user selector, or a client-supplied ID. Keep the verified principal request-local.
6. Reuse this exact transaction for all ORM work, including lazy loads. Commit once before sending the response. Roll back on failure, release the connection, and never cache tickets or retry a consumed ticket. One ticket permits one committed transaction. Map PostgreSQL 42501 to HTTP 403 without SQL, parameters or tokens. A filtered read can be empty, and a denied UPDATE or DELETE can affect zero rows. Review jobs and background tasks separately. Never forward a browser ticket to a worker.

## When the environment is incomplete

Local prerequisites are Node 22+, Bash, OpenSSL and Docker Compose 2.33.1+. Schema inspection needs psql. If the CLI is missing, use a matching checked-out CLI via `node /path/to/goverun/cli/bin.mjs` when available. If inspection is unavailable, infer only the fields supported by project evidence, label the result as a draft and identify what remains unverified. For example, an app that only lists and adds its own tasks can use this policy.

```json
{
  "appId": "tasks",
  "schema": "public",
  "tables": {
    "tasks": {
      "owner": "user_id",
      "select": ["title"],
      "insert": ["user_id", "title"],
      "update": [],
      "delete": false
    }
  }
}
```

With a prepared policy, `goverun inspect --link` rechecks the development catalog without replacing the file. Exercise real browser form submissions as well as GETs. For same-origin HTML forms, check the browser sends its origin. A page-level `<meta name="referrer" content="same-origin">` avoids a null origin on form POSTs. Keep the Core’s origin check intact.

## Prove the integration

- When local deployment is requested, run the real `goverun deploy`. For an HTTP-only app confirm it does not depend on governed SQL. For ORM apps verify the CLI inspected the intended tables. A running container alone does not demonstrate enforcement.
- In an isolated local tenant use two fictional users with `goverun access APP editor USER`, `goverun access APP viewer USER` and `goverun login APP USER`. Keep sign-in links private. Test two distinct sessions, an allowed write, a refused write, independent row visibility and revocation. Verify committed changes using `goverun audit APP`. Local editor grants own read, create and update. It grants no delete.
- If claiming database enforcement, also verify a read without an application owner filter in a disposable test, and zero rows without a valid binding using the application database role. Do not ship test endpoints. State exactly what was tested and where. Shared application code can see data it legitimately receives.
