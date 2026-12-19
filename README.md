# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server that enables organizations to enforce access policies, control data access, and audit changes across internal apps and AI agents, regardless of how they’re built.

[Governance model](./GOVERNANCE-MODEL.md) · [Deploy your app](#deploy-your-app) · [Connect your ORM](#connect-your-orm)

## Getting started

You’ll need Node.js 22+ and Docker with Compose 2.33.1+.

### Deploy your app

Install the CLI and the [Goverun skill](./skills/goverun/SKILL.md) for Codex, then start your local server.

```sh
npm install -g goverun@0.3.0
npx skills add "$(npm root -g)/goverun" --skill goverun -g -a codex
goverun up
```

If you only need the server, run `npx goverun@0.3.0 up`.

Enter your organization name and administrator email. Your browser opens so you can create a passkey. Confirm with Touch ID, your device PIN or a security key to sign in. See [sign-in options](cli/README.md#sign-in-options) to add a backup passkey or use an authenticator app. Existing installations with test identities need a [fresh profile](#self-hosting).

Open your existing project in Codex and send this prompt.

> $goverun connect my existing app to Goverun

The agent prepares your HTTP server, connects your ORM to PostgreSQL if needed, and verifies sign-in and an app request in a temporary local deployment. Review the changes, especially what users can read and write. Once the skill confirms your local administrator session, run this command from your app directory.

```sh
goverun deploy
```

Run `goverun login APP` with the deployed app ID to open it as yourself. Keep the one-time link private. To give a colleague access, [invite them](#permissions-and-audit-logs). For a shared installation, follow the [Kubernetes guide](./deploy/onprem/README.md).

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

Keep your models and migrations. Follow the [app integration contract](./GOVERNANCE-MODEL.md#app-integration-contract) and apply your migrations to development PostgreSQL first. Goverun reads the resulting tables and creates a separate, governed schema. There’s no second copy of your models to maintain.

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
| `mapped` | The employee whose verified profile ID matches the integer owner column. |
| `parent` | The owner of a referenced private row, such as the order behind a line item. |
| `shared` | Everyone with table read access. Apps cannot change these rows. |

An empty scope blocks deployment. See the [shop policies](./skills/goverun/references/postgresql.md#scope-every-table) and [how a tenant links customer accounts](./deploy/onprem/README.md#link-an-existing-customer).

3. Connect your ORM to the injected `DATABASE_URL`. Use the app ID as the schema. Begin a `READ COMMITTED` transaction and bind the server-side request ticket before your first query.

```python
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": request.headers["X-Goverun-Ticket"]})
    titles = db.scalars(select(Expense.title)).all()
```

4. Run `goverun deploy`. The app starts with empty tables. For apps with integer customer IDs, choose how users get a profile before the first deployment.

- **New profiles.** Declare [automatic profiles](./skills/goverun/references/postgresql.md#automatic-private-profiles) in your policy. Goverun creates a private profile the first time an authorized employee opens the app.
- **Existing accounts.** Keep [manual linking](./deploy/onprem/README.md#link-an-existing-customer). Verify the employee and the customer record, then run `goverun link-user --app shop "$EMAIL" "$CUSTOMER_ID"`. No account is matched by email alone.

If you expand a policy later, reapply the local editor role with `goverun access shop editor "$EMAIL"` to grant the new permissions. Run `goverun audit <app-id>` with your app ID to see the schema revision and committed changes. For Kubernetes, [submit a revision for approval](./deploy/onprem/README.md#review-an-orm-deployment).

Every deployment reads the catalog again. The CLI sends selected table definitions and access rules to Core. Schema inspection sends no rows, credentials or migration scripts. Keep sensitive files out of the Docker build context. Keep `governance.json` in version control.

<details>
<summary>Supported PostgreSQL schemas and changes</summary>

Use ordinary tables with lowercase names and a single `id` primary key (UUID or generated integer/bigint). PostgreSQL generates new IDs. Version 2 also supports mixed-case columns and same-schema enums. Private tables need a required owner field. On permitted rows, IDs and owners are immutable and readable. Other fields start private. [Protected reads](./deploy/onprem/README.md#protect-a-read-or-transfer) remove direct SQL access to the whole table, including its keys.

- Supported fields include text, varchar, integer types, UUID, boolean, date, timestamps, numeric, double precision, JSONB and text arrays. Select only approved columns. Avoid implicit `RETURNING *`.
- Version 2 preserves simple `CHECK (status IN (...))` lists on text and varchar columns. Each list must contain 1–128 distinct labels of up to 63 ASCII characters. Labels can contain letters, digits, underscores, spaces and hyphens and must start with a letter, digit or underscore.
- The ORM can supply `created_at` and `updated_at` timestamps without database defaults in version 2. Grant inserts explicitly. Only `updated_at` can change. Goverun records audit time separately. Server-managed timestamps remain read-only.
- For read-only catalogs and mapped identity tables owned by `id`, version 2 supports `importOnly` for required private fields without defaults. A reviewed import can populate these fields. The app cannot read or write them.
- Ordinary btree indexes can use up to eight keys. Unique indexes must include the owner except on read-only catalogs and mapped identity tables owned by `id`. Private records can reference a shared product. Related private records must share an owner or inherit it through one parent key. Cascades, triggers, generated expressions, other check constraints and custom defaults are excluded.
- Review every skipped table. Add new tables, compatible indexes, relationships or nullable columns without defaults. The Core checks the previous catalog, refuses destructive changes and never replays developer SQL. A migration that updates rows in development does not update tenant data. See [reviewed data imports](./deploy/onprem/README.md#transfer-existing-rows).
- Start with a new app ID. Existing manifest apps retain their deployment path. An in-place conversion of a manifest app requires a separate transition.

</details>

### Create a new app

```sh
goverun init tasks
```

This creates a [Next.js task list](./next) in `tasks/` and deploys it locally. Run `goverun login tasks` to open it. Choose a different directory name to give your app a different ID.

[Deploy to Kubernetes](./deploy/onprem/README.md#deploy-an-app) · [Browse examples](#examples)

## How it works

![Goverun checks identity, permissions and delegation between your apps, AI agents and the resources they use.](./assets/goverun.svg)

## Permissions and audit logs

Each employee has one account across the organization. On a shared installation, set `GOVERUN_SERVER` to the HTTPS address of Core. As an administrator, set `EMAIL` to your colleague’s address and `APP` to your deployed app ID.

```sh
goverun users invite "$EMAIL"
```

Send the one-time code privately. The invitation expires in 24 hours. Your colleague runs `goverun activate` on their own machine to create a passkey. Activation alone grants no app access.

```sh
goverun users
goverun access "$APP" viewer "$EMAIL"
goverun access "$APP" --user "$EMAIL"
```

Your colleague can now run `goverun login "$APP"`. The CLI only opens apps as the signed-in user. Change access at any time, without redeploying.

```sh
goverun access "$APP" editor "$EMAIL"
goverun audit "$APP" --user "$EMAIL"
goverun access "$APP" none "$EMAIL"
goverun audit "$APP" --denied
```

Use `goverun users disable "$EMAIL"` to suspend a member across apps. See the [CLI guide](./cli/README.md) for role assignments and account recovery.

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

**Docker Compose** runs locally with native accounts on ports `9100` and `9101`. Docker builds your app and uses prebuilt Goverun images. To run a second isolated installation, set these variables in the same shell before running any CLI commands.

```sh
export GOVERUN_HOME="$HOME/.goverun-test" GOVERUN_PROJECT=goverun-test
export GOVERUN_CORE_PORT=19100 GOVERUN_WEB_PORT=19101
```

- If Docker has exhausted its default address pools, set `GOVERUN_SUBNET_PREFIX` to the first two octets of an unused private /16 such as `10.245` before starting a fresh local project. The CLI allocates a separate /24 per network.
- Sign-in links expire after 90 seconds. Run `goverun login tasks` to get a new one.
- `goverun stop` pauses local services. `goverun down` removes the containers and networks. Both keep your data. Run `goverun up` to resume.
- To start over, run `goverun down -v`, confirm with `y`, then run `goverun up`. This permanently deletes the local organization, accounts, deployments, app data and audit history. Your app source files and development databases stay intact.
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

Run `node --test tests/distribution/checks.mjs` for CLI checks and `bash tests/distribution/accounts.sh /path/to/goverun-cli.tgz` for account, MFA and access tests. Set `GOVERUN_TEST_SCALE=1` for 200 additional accounts with distinct authenticators. Run the same script separately with `GOVERUN_TEST_PASSKEYS=1` to test the CLI with Chromium’s virtual WebAuthn authenticators. Run `bash tests/distribution/identity.sh /path/to/goverun-cli.tgz` with the matching Core image available locally to exercise tenant bootstrap and CLI sign-in against a disposable OIDC provider. With a matching package and `psql`, run `tests/orm/run.sh /path/to/goverun-cli.tgz` for 200 users each on [SQLAlchemy](tests/orm/claims), [Next.js and Prisma](tests/orm/procurement), [Hibernate](tests/orm/support), [GORM](tests/orm/inventory) and a [seven-table shop](tests/orm/shop). These fixtures deliberately attempt prohibited operations. Keep them out of deployments. The [replicated kind suite](./deploy/onprem/README.md#test-on-kind) runs the full developer, reviewer and operator flow against two tenants.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
