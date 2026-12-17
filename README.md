# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents. Manage permissions, delegate access to agents, and audit changes across your organization.

[![Watch the Goverun demo on YouTube (4:59) — access controls for internal apps and AI agents](./assets/goverun-demo.png)](https://www.youtube.com/watch?v=5-3QN7xrM_k)

## Getting Started

Try Goverun with a working expense app. You’ll need Node.js 22+ and Docker with Compose 2.33.1+.

Use the CLI archive from the same release as the server. The examples below target 0.2.0. The 0.1.0 CLI predates the Playground and ORM commands.

```sh
npm install -g ./goverun-cli-0.2.0.tgz
goverun demo
```

The **Playground** opens in your browser. You’re the demo operator. Switch between local test accounts, change permissions and inspect requests and database writes.

1. Submit Léa’s train ticket. Switch to Paul and try to submit his taxi receipt.
2. Give Paul the **Editor** role and retry. Compare the same SQL query under both accounts.
3. Ask the Finance Agent to approve the taxi, first as Paul, then as his manager, Sarah. Change the agent’s permissions and check the audit trail.

The [demo](./playground) runs Next.js, Goverun and PostgreSQL in a separate Docker project. The agent calls a real Core tool with a fixed instruction. No AI provider or API key is required. Use sample data only. Anyone with the private local link can control the demo accounts.

Use `goverun demo --no-open` to print the link without opening a browser. Pause with `goverun demo stop` and resume with `goverun demo`. Run `goverun demo reset` to erase the playground data.

### Deploy your app

From your project directory, start the local server. You’ll need Bash, OpenSSL and free ports `9100` and `9101`.

```sh
goverun up
```

Your Dockerfile should start an HTTP server on `0.0.0.0:8080`. Keep credentials out of the build context with a `.dockerignore`.

**Using PostgreSQL?** [Connect your ORM](#connect-your-orm) first. For an HTTP-only app, run this from your project directory.

```sh
goverun deploy
```

Open the sign-in link printed by the CLI. Goverun checks access, forwards the verified identity in `X-Goverun-User` and `X-Goverun-Email`, and logs each request. An app without a data contract receives no database credentials.

### Use a coding agent

The [Goverun skill](./skills/goverun/SKILL.md) helps your agent connect an existing app. Install it from the CLI package with `npx skills add "$(npm root -g)/goverun" --skill goverun`. Open the app in your coding agent and ask it to prepare the integration.

> Use $goverun to prepare this app for local deployment. Keep my framework and ORM. Each employee should only see their own records.

Review the changes, then run `goverun deploy` in your app directory. The CLI starts local Docker Compose. Team deployments still require the [tenant review flow](./deploy/onprem/README.md#review-an-orm-deployment).

### Connect your ORM

Keep your models and migrations. Apply them to development PostgreSQL first. Goverun reads the resulting tables and creates a separate, governed schema. There’s no second copy of your models to maintain.

1. Install `psql`. Set `GOVERUN_DEV_DATABASE_URL` to your migrated development database outside the project. For a database on `127.0.0.1` or `[::1]`, link it once.

```sh
goverun inspect --link
```

Use `--schema NAME` for a source schema other than `public` and `--app ID` to override the directory name. Linking saves the URL, including its password, in a private file under `~/.goverun/sources`. Use `goverun inspect` without `--link` to supply the URL on each deployment. Remote deployments always require an explicit source.

2. Review `governance.json`. Choose the owner and grant the columns the app needs. For the [SQLAlchemy example](./examples/orm-expenses/app.py), edit `tables.expenses`.

```json
{
  "owner": "employee_id",
  "select": ["title"],
  "insert": ["employee_id", "title"],
  "update": ["title"],
  "delete": false
}
```

3. Connect your ORM to the injected `DATABASE_URL`. Use the app ID as the schema. Begin a `READ COMMITTED` transaction and bind the server-side request ticket before your first query.

```python
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": request.headers["X-Goverun-Ticket"]})
    titles = db.scalars(select(Expense.title)).all()
```

4. Deploy and open the sign-in link.

```sh
goverun deploy
```

Run `goverun audit claims` to see the schema revision and committed changes. For Kubernetes, [submit a revision for approval](./deploy/onprem/README.md#review-an-orm-deployment).

Every deployment reads the catalog again. The CLI sends selected table definitions and access rules to Core. Schema inspection sends no rows, credentials or migration scripts. Keep sensitive files out of the Docker build context. Keep `governance.json` in version control. Existing projects using `manifest.json` keep their current deployment path.

<details>
<summary>Supported PostgreSQL schemas and changes</summary>

Use ordinary tables with lowercase identifiers. Each needs a single `id` primary key (UUID or generated integer/bigint) and a required owner column (UUID or text containing the canonical user UUID). Goverun generates IDs in PostgreSQL, including for UUID keys without a source default. Keep IDs and owners immutable. On permitted rows, these two fields are readable. Other columns start private.

- Supported fields include text, varchar, integer types, UUID, boolean, date, timestamps, numeric, double precision, JSONB and text arrays. Goverun manages `created_at` and `updated_at` as required timestamptz fields with a server default. Select only approved columns. Avoid implicit `RETURNING *`.
- Ordinary btree indexes can use up to eight keys. Unique indexes must include the owner. A single-column foreign key to another governed table’s `id` becomes a same-owner relationship. Both tables must use the same owner type. Cascades, triggers, generated expressions, check constraints and custom defaults are excluded.
- Review every skipped table. Add new tables, compatible indexes, relationships or nullable columns without defaults. The Core checks the previous catalog, refuses destructive changes and never replays developer SQL. A migration that updates rows in development does not update tenant data. See [reviewed data imports](./deploy/onprem/README.md#transfer-existing-rows).
- Start with a new app ID. Existing manifest apps retain their deployment path. An in-place conversion of a manifest app requires a separate transition.

</details>

### Create a new app

```sh
goverun init tasks
```

This creates a [Next.js task list](./next) in `tasks/` and deploys it locally. Open the sign-in link in the terminal to use the test account `dev@tasks.test`. Choose a different directory name to give your app a different ID.

[Deploy to Kubernetes](./deploy/onprem/README.md#deploy-an-app) · [Browse examples](#examples)

## How it works

![Goverun checks identity, permissions and delegation between your apps, AI agents and the resources they use.](./assets/goverun.svg)

## Permissions and audit logs

Change permissions on a running app without redeploying it.

| Command | Result |
| --- | --- |
| `goverun access tasks viewer` | Switch to read-only access. Adding a task returns **Permission denied**. |
| `goverun access tasks editor` | Restore access to add and complete tasks. |
| `goverun audit tasks` | See who changed each task and which request triggered the change. |

<details>
<summary>Try the same app as a second user</summary>

```bash
goverun access tasks editor sam
goverun login tasks sam
```

After adding a task as yourself, open Sam’s link in a private window. Sam sees an empty checklist. Both sessions use the [same query](./next/app/page.tsx) and [connection pool](./next/app/database.ts). PostgreSQL applies the row policy for each transaction.

Run `goverun access tasks none sam` and refresh the page. Goverun returns HTTP 403 before the request reaches the app.

</details>

## Examples

| App | Stack | What to look for |
| --- | --- | --- |
| [Release checklist](./next/app) | Next.js and Postgres.js | Server rendering and Server Actions |
| [Import an ORM schema](./examples/orm-expenses) | Python and SQLAlchemy | Separate column access from the database model |
| [Expenses](./examples/onprem-governance/apps/expenses/pooled.py) | Python and SQLAlchemy | Row policies and file access |
| [Purchase requests](./examples/onprem-governance/apps/procurement/pooled.mjs) | Node.js and Prisma | Transactions on a shared pool |
| [Support tickets](./examples/onprem-governance/apps/support/src/main/java/demo/Pooled.java) | Java and Hibernate | Reads and writes under the caller’s identity |
| [Review agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Tool calls on behalf of an employee |

## Self-hosting

**Docker Compose** runs locally with test identities. Keep ports `9100` and `9101` free. Docker builds your app and pulls prebuilt Goverun images.

- Sign-in links expire after 90 seconds. Run `goverun login tasks` to get a new one.
- Use `goverun stop` to pause the project and `goverun up` to resume it.
- Keep `~/.goverun/` private. It contains session and connector credentials.

**Kubernetes** uses one namespace per tenant. The replicated profile runs two Core replicas and three PostgreSQL instances. Users share the app’s pods. See [Deploy on Kubernetes](./deploy/onprem/README.md).

Deploy apps you trust to handle the data they receive. Users share the same application process. Row policies apply to governed PostgreSQL tables. External stores need their own access controls.

## Contributing

Run the browser and isolation tests from a fresh checkout with Node.js 22 and Docker. The suite deploys two apps and exercises four permission profiles across 200 test users.

```sh
npm ci --prefix tests/web --ignore-scripts
tests/web/node_modules/.bin/playwright-core install chromium
export COMPOSE_PROJECT_NAME=gvrtest
./tests/web/verify.sh
./goverun stop
```

Run `node --test tests/distribution/checks.mjs` for CLI checks. With a matching package and `psql`, run `tests/orm/run.sh /path/to/goverun-cli-0.2.0.tgz` for 200 users each on [SQLAlchemy](tests/orm/claims), [Next.js and Prisma](tests/orm/procurement), [Hibernate](tests/orm/support) and [GORM](tests/orm/inventory). These fixtures deliberately attempt prohibited operations. Keep them out of deployments. The [replicated kind suite](./deploy/onprem/README.md#test-on-kind) runs the full developer, reviewer and operator flow against two tenants.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
