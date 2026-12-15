# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents. Manage permissions, delegate access to agents, and audit changes across your organization.

![Goverun checks identity, permissions and delegation between your apps, AI agents and the resources they use.](./assets/goverun.svg)

## Getting Started

Create and deploy your first app locally with Docker Compose 2.33.1 or later.

```bash
git clone https://github.com/RootCX/goverun.git
cd goverun
./goverun up
./goverun create tasks
./goverun deploy tasks
```

Open the link in your terminal to sign in to the [example app](./next).

- [Deploy an existing app](#bring-your-own-app)
- [Explore the examples](#examples)
- [Deploy on Kubernetes](./deploy/onprem/README.md)

## Bring your own app

Put your app and its Dockerfile in `apps/portal/`. Listen on `0.0.0.0` using the supplied `PORT` (`8080`). Keep secrets out of the build context with a `.dockerignore`.

```sh
./goverun deploy portal
```

Goverun checks access, sends the user’s identity in `X-Goverun-User` and `X-Goverun-Email`, and logs each request. No SDK required.

### Connect your ORM

To enforce row-level permissions, declare your tables and their `uuid` owner fields in [`manifest.json`](./next/manifest.json). Set `appId` to the directory name. Connect to `DATABASE_URL`. Start a `READ COMMITTED` transaction and pass the `X-Goverun-Ticket` header as `$1` in your first statement.

```sql
SELECT pooled.bind($1)
```

Run your queries in that transaction. Each ticket covers one commit. Keep it on the server. See the [SQLAlchemy example](./tests/web/fixture/server.py) or the [Next.js transaction helper](./next/app/database.ts).

## Permissions and audit logs

Change permissions on a running app without redeploying it.

| Command | Result |
| --- | --- |
| `./goverun access tasks viewer` | Switch to read-only access. Adding a task returns **Permission denied**. |
| `./goverun access tasks editor` | Restore access to add and complete tasks. |
| `./goverun audit tasks` | See who changed each task and which request triggered the change. |

<details>
<summary>Try the same app as a second user</summary>

```bash
./goverun access tasks editor sam
./goverun login tasks sam
```

After adding a task as yourself, open Sam’s link in a private window. Sam sees an empty checklist. Both sessions use the [same query](./next/app/page.tsx) and [connection pool](./next/app/database.ts). PostgreSQL applies the row policy for each transaction.

Run `./goverun access tasks none sam` and refresh the page. Goverun returns HTTP 403 before the request reaches the app.

</details>

## Examples

| App | Stack | What to look for |
| --- | --- | --- |
| [Release checklist](./next/app) | Next.js and Postgres.js | Server rendering and Server Actions |
| [Expenses](./examples/onprem-governance/apps/expenses/pooled.py) | Python and SQLAlchemy | Row policies and file access |
| [Purchase requests](./examples/onprem-governance/apps/procurement/pooled.mjs) | Node.js and Prisma | Transactions on a shared pool |
| [Support tickets](./examples/onprem-governance/apps/support/src/main/java/demo/Pooled.java) | Java and Hibernate | Reads and writes under the caller’s identity |
| [Review agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Tool calls on behalf of an employee |

## Self-hosting

**Docker Compose** runs locally with test identities. You’ll need Git, Bash, OpenSSL, and free ports `9100` and `9101`. The first build can take several minutes.

- Sign-in links expire after 90 seconds. Run `./goverun login tasks` to get a new one.
- Use `./goverun stop` to pause the project and `./goverun up` to resume it.
- Keep `.goverun/` private. It contains connector credentials.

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

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
