# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents. Manage permissions, delegate access to agents, and audit changes across your organization.

![Goverun checks identity, permissions and delegation between your apps, AI agents and the resources they use.](./assets/goverun.svg)

## Getting Started

Install the [Goverun CLI](https://github.com/RootCX/goverun/releases/latest) with Node.js 22 or later. To run apps locally, you’ll also need Docker Compose 2.33.1+, Bash and OpenSSL.

```sh
npm install -g https://github.com/RootCX/goverun/releases/download/v0.1.0/goverun-cli-0.1.0.tgz
```

### Create a new app

```sh
goverun init tasks
```

Goverun starts the server, creates a [Next.js app](./next) in `tasks/` and deploys it to your machine. Open the link in your terminal and add a task.

Try `goverun access tasks viewer` and add another task. You’ll see **Permission denied**. Run `goverun audit tasks` to inspect the requests and your first write.

<details>
<summary>Run with npx instead</summary>

```sh
npx -y https://github.com/RootCX/goverun/releases/download/v0.1.0/goverun-cli-0.1.0.tgz init tasks
```

</details>

### Deploy an existing app

Run this from the directory containing your Dockerfile. Your HTTP server should listen on `0.0.0.0:8080`. Exclude secrets from the build context with a `.dockerignore`.

```sh
goverun deploy
```

Goverun checks access, forwards the user’s identity in `X-Goverun-User` and `X-Goverun-Email`, and logs each request. An app without a data contract receives no database credentials.

[Deploy to Kubernetes](./deploy/onprem/README.md#deploy-an-app) · [Browse examples](#examples)

### Connect your ORM

To enforce row-level permissions, declare your tables and their `uuid` owner fields in [`manifest.json`](./next/manifest.json). Choose a unique lowercase `appId`. Connect to `DATABASE_URL`. Start a `READ COMMITTED` transaction and pass the `X-Goverun-Ticket` header as `$1` in your first statement.

```sql
SELECT pooled.bind($1)
```

Run your queries in that transaction. Each ticket covers one commit. Keep it on the server. See the [SQLAlchemy example](./tests/web/fixture/server.py) or the [Next.js transaction helper](./next/app/database.ts).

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

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
