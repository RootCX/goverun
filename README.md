# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server that enables organizations to enforce access policies, control data access, and audit changes across internal apps and AI agents, regardless of how they’re built.

[Governance model](./GOVERNANCE-MODEL.md) · [Deploy your app](#deploy-your-app) · [Connect your ORM](#connect-your-orm) · [Try the Playground](#try-the-playground) · [Watch the demo](https://www.youtube.com/watch?v=5-3QN7xrM_k)

## Getting started

You’ll need Node.js 22+ and Docker with Compose 2.33.1+.

### Deploy your app

Install the CLI and the [Goverun skill](./skills/goverun/SKILL.md) from the same build. This development branch uses a local package. For the published CLI, see the [stable guide](https://github.com/RootCX/goverun/blob/v0.2.0/README.md).

```sh
npm install -g ./goverun-cli.tgz
npx skills add "$(npm root -g)/goverun" --skill goverun
```

Open your existing project in Codex and send this prompt.

> $goverun connect my existing app to Goverun

The agent prepares your HTTP server, connects your ORM to PostgreSQL if needed, and verifies sign-in and an app request in a temporary local deployment. Review the changes, especially what users can read and write. Then run one command from your app directory.

```sh
goverun deploy
```

Goverun starts locally and prints a private sign-in link. Open it within 90 seconds. Local deployments use test identities. To deploy for your team, follow the [Kubernetes deployment guide](./deploy/onprem/README.md#deploy-an-app).

### See what’s running

Run `goverun ps` to list local apps. To inspect your company’s Kubernetes deployment, sign in to Core with the same CLI. You don’t need Docker or a kubeconfig on your laptop.

```sh
export GOVERUN_SERVER=https://core.example.com
goverun login
goverun ps
```

Pass an app ID from anywhere, or omit it inside a connected project.

| Command | What you’ll see |
| --- | --- |
| `goverun describe` | Services, deployment and row security for each table |
| `goverun access` | App grants and customer links |
| `goverun access --user lea@example.com` | One account’s grants on the company server |
| `goverun audit` | Recent activity and denials |
| `goverun audit --changes` | Database writes that committed |
| `goverun logs -f` | Application output when log access is enabled |

Core checks your permissions on each request. The [Kubernetes guide](./deploy/onprem/README.md#company-cli) covers roles, replica counts and logs. Run `unset GOVERUN_SERVER` to return to [local apps](./cli/README.md#inspect-local-apps).

### Connect manually

Use Bash, OpenSSL and [two free ports](#self-hosting). Your Dockerfile should start an HTTP server on `0.0.0.0:8080` before connecting to SQL. Exclude credentials from the build context with a `.dockerignore`. Local app containers run on an internal network. Check external dependencies before deploying.

For an HTTP-only app, use the verified identity in `X-Goverun-User` and `X-Goverun-Email`. An app without a data contract receives no database credentials. Run `goverun check` to test startup without deployment credentials or a network connection, then `goverun deploy`.

### Connect your ORM

Keep your models and migrations. Apply them to development PostgreSQL first. Goverun reads the resulting tables and creates a separate, governed schema. There’s no second copy of your models to maintain.

1. For a running local PostgreSQL Compose service named `db` in the project directory, use its default database without exposing a port.

```sh
goverun inspect --compose db --link
```

For a direct connection, install `psql`, set `GOVERUN_DEV_DATABASE_URL` outside the project, and run `goverun inspect --link`. Add `--catalog` in place of `--link` to review metadata without changing a policy or saving a connection.

Use `--schema NAME` for a source schema other than `public` and `--app ID` to override the directory name. Linking saves the Compose project and service names or the loopback URL, including its password, in a private file under `~/.goverun/sources`. If you skip linking, supply the URL on every deployment. Remote deployments always require an explicit source.

2. Review `governance.json`. It lists permissions. Your ORM still defines the schema. Choose a scope for each table and grant only the fields your app needs. For the [SQLAlchemy example](./examples/orm-expenses/app.py), edit `tables.expenses`.

```json
{
  "scope": "user",
  "owner": "employee_id",
  "select": ["title"],
  "insert": ["employee_id", "title"],
  "update": ["title"],
  "delete": false
}
```

For a shop, grant everyone access to the product catalog and limit each customer to their own orders. The database applies the rule even when a query omits the customer filter.

| Scope | Who can see a row with read permission? |
| --- | --- |
| `user` | The employee whose Goverun UUID matches the owner column. |
| `mapped` | The employee linked to the integer owner ID by an identity administrator. |
| `parent` | The owner of a referenced private row, such as the order behind a line item. |
| `shared` | Everyone with table read access. Apps cannot change these rows. |

An empty scope blocks deployment. See the [shop policies](./skills/goverun/references/postgresql.md#scope-every-table) and [how a tenant links customer accounts](./deploy/onprem/README.md#link-an-existing-customer).

3. Connect your ORM to the injected `DATABASE_URL`. Use the app ID as the schema. Begin a `READ COMMITTED` transaction and bind the server-side request ticket before your first query.

```python
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": request.headers["X-Goverun-Ticket"]})
    titles = db.scalars(select(Expense.title)).all()
```

4. Deploy and open the sign-in link. For a first local visit, the skill can include a small synthetic catalog and test identity with `goverun inspect --link --sample FILE`. [Sample format](./skills/goverun/SKILL.md#make-the-first-local-visit-useful). Existing apps skip this setup on redeployment. The company deployment path never uses local samples.

```sh
goverun deploy
```

For a local shop without samples and with the [example schema](./skills/goverun/references/postgresql.md#scope-every-table), seed a synthetic customer and product once. Linking an identity does not create a customer. A missing link leaves private rows inaccessible.

```sh
fixtures=$(mktemp -d)
echo '{"table":"users","rows":[{"id":42,"name":"Paul"}]}' > "$fixtures/users.json"
echo '{"table":"products","rows":[{"id":7,"name":"Notebook","price":12}]}' > "$fixtures/products.json"
goverun seed --app shop "$fixtures/users.json"
goverun seed --app shop "$fixtures/products.json"
goverun access shop editor paul
goverun link-user --app shop paul 42
goverun login shop paul
```

If you expand a policy later, reapply the local editor role with `goverun access shop editor paul` to grant the new permissions. Run `goverun audit <app-id>` with your app ID to see the schema revision and committed changes. For Kubernetes, [submit a revision for approval](./deploy/onprem/README.md#review-an-orm-deployment).

Every deployment reads the catalog again. The CLI sends selected table definitions and access rules to Core. Schema inspection sends no rows, credentials or migration scripts. Keep sensitive files out of the Docker build context. Keep `governance.json` in version control.

<details>
<summary>Supported PostgreSQL schemas and changes</summary>

Use ordinary tables with lowercase names and a single `id` primary key (UUID or generated integer/bigint). PostgreSQL generates new IDs. Version 2 also supports mixed-case columns and same-schema enums. Private tables need a required owner field. On permitted rows, IDs and owners are immutable and readable. Other fields start private. [Protected reads](./deploy/onprem/README.md#protect-a-read-or-transfer) remove direct SQL access to the whole table, including its keys.

- Supported fields include text, varchar, integer types, UUID, boolean, date, timestamps, numeric, double precision, JSONB and text arrays. Goverun manages `created_at` and `updated_at` as required timestamptz fields with a server default. Select only approved columns. Avoid implicit `RETURNING *`.
- Ordinary btree indexes can use up to eight keys. Unique indexes must include the owner except on read-only catalogs and mapped identity tables owned by `id`. Private records can reference a shared product. Related private records must share an owner or inherit it through one parent key. Cascades, triggers, generated expressions, check constraints and custom defaults are excluded.
- Review every skipped table. Add new tables, compatible indexes, relationships or nullable columns without defaults. The Core checks the previous catalog, refuses destructive changes and never replays developer SQL. A migration that updates rows in development does not update tenant data. See [reviewed data imports](./deploy/onprem/README.md#transfer-existing-rows).
- Start with a new app ID. Existing manifest apps retain their deployment path. An in-place conversion of a manifest app requires a separate transition.

</details>

### Create a new app

```sh
goverun init tasks
```

This creates a [Next.js task list](./next) in `tasks/` and deploys it locally. Open the sign-in link in the terminal to use the test account `dev@tasks.test`. Choose a different directory name to give your app a different ID.

[Deploy to Kubernetes](./deploy/onprem/README.md#deploy-an-app) · [Browse examples](#examples)

### Try the Playground

Run the expense app locally with sample data.

```sh
goverun demo
```

The Playground opens in your browser. Switch between test accounts, change permissions, and inspect requests and database writes.

1. Submit Léa’s train ticket. Switch to Paul and try to submit his taxi receipt.
2. Give Paul the **Editor** role and retry. Compare the same SQL query under both accounts.
3. Ask the Finance Agent to approve the taxi, first as Paul, then as his manager, Sarah. Change the agent’s permissions and check the audit trail.

The [Playground](./playground) runs Next.js, Goverun, and PostgreSQL in a separate Docker project. The agent calls a real Core tool with a fixed instruction. You don’t need an AI provider or API key. Keep the local link private. Anyone with the link can control the test accounts.

Add `--no-open` to print the link without opening a browser. Run `goverun demo stop` to pause the Playground. Repeat the first command to resume, or run `goverun demo reset` to erase its data.

[![Watch the Goverun demo on YouTube](./assets/goverun-demo.png)](https://www.youtube.com/watch?v=5-3QN7xrM_k)

## How it works

![Goverun checks identity, permissions and delegation between your apps, AI agents and the resources they use.](./assets/goverun.svg)

## Permissions and audit logs

Use the [task list](#create-a-new-app) to change permissions without redeploying the app.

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

**Docker Compose** runs locally with test identities on ports `9100` and `9101`. Docker builds your app and uses prebuilt Goverun images. To run a second isolated installation, set these variables in the same shell before running any CLI commands.

```sh
export GOVERUN_HOME="$HOME/.goverun-test" GOVERUN_PROJECT=goverun-test
export GOVERUN_CORE_PORT=19100 GOVERUN_WEB_PORT=19101
```

- If Docker has exhausted its default address pools, set `GOVERUN_SUBNET_PREFIX` to the first two octets of an unused private /16 such as `10.245` before starting a fresh local project. The CLI allocates a separate /24 per network.
- Sign-in links expire after 90 seconds. Run `goverun login tasks` to get a new one.
- Use `goverun stop` to pause the project and `goverun up` to resume it.
- Keep `~/.goverun/` private. It contains session and connector credentials.

**Kubernetes** uses one namespace per tenant. The replicated profile runs two Core replicas and three PostgreSQL instances. Users share the app’s pods. See [Deploy on Kubernetes](./deploy/onprem/README.md).

Review the [governance model](./GOVERNANCE-MODEL.md) before granting an app access to company data.

## Contributing

Run the browser and isolation tests from a fresh checkout with Node.js 22+, Docker Compose 2.33.1+ and free ports 9100 and 9101. The suite deploys two apps and exercises four permission profiles across 200 test users.

```sh
npm ci --prefix tests/web --ignore-scripts
tests/web/node_modules/.bin/playwright-core install chromium
export COMPOSE_PROJECT_NAME=gvrtest
./tests/web/verify.sh
./goverun stop
```

Run `node --test tests/distribution/checks.mjs` for CLI checks. Run `bash tests/distribution/identity.sh /path/to/goverun-cli.tgz` with the matching Core image available locally to exercise tenant bootstrap and CLI sign-in against a disposable OIDC provider. With a matching package and `psql`, run `tests/orm/run.sh /path/to/goverun-cli.tgz` for 200 users each on [SQLAlchemy](tests/orm/claims), [Next.js and Prisma](tests/orm/procurement), [Hibernate](tests/orm/support), [GORM](tests/orm/inventory) and a [seven-table shop](tests/orm/shop). These fixtures deliberately attempt prohibited operations. Keep them out of deployments. The [replicated kind suite](./deploy/onprem/README.md#test-on-kind) runs the full developer, reviewer and operator flow against two tenants.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
