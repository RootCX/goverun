# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents. Manage permissions, delegate access to agents, and audit changes across your organization.

[![Watch the Goverun demo on YouTube (4:59) — access controls for internal apps and AI agents](./assets/goverun-demo.png)](https://www.youtube.com/watch?v=5-3QN7xrM_k)

## Getting Started

Try Goverun with a working expense app. You’ll need Node.js 22+ and Docker with Compose 2.33.1+.

```sh
npx goverun demo
```

The **Playground** opens in your browser. You’re the demo operator. Switch between local test accounts, change permissions and inspect requests and database writes.

1. Submit Léa’s train ticket. Switch to Paul and try to submit his taxi receipt.
2. Give Paul the **Editor** role and retry. Compare the same SQL query under both accounts.
3. Ask the Finance Agent to approve the taxi, first as Paul, then as his manager, Sarah. Change the agent’s permissions and check the audit trail.

The [demo](./playground) runs Next.js, Goverun and PostgreSQL in a separate Docker project. The agent calls a real Core tool with a fixed instruction. No AI provider or API key is required. Use sample data only. Anyone with the private local link can control the demo accounts.

Use `npx goverun demo --no-open` to print the link without opening a browser. Pause with `npx goverun demo stop` and resume with `npx goverun demo`. Run `npx goverun demo reset` to erase the playground data.

### Create a new app

For your own apps, you’ll also need Bash, OpenSSL and free ports `9100` and `9101`.

```sh
npx goverun init tasks
```

This creates a [Next.js task list](./next) in `tasks/` and deploys it locally. Open the sign-in link in the terminal to use the test account `dev@tasks.test`. Choose a different directory name to give your app a different ID.

### Deploy an existing app

Run this from the directory containing your Dockerfile. Your HTTP server should listen on `0.0.0.0:8080`. Exclude secrets from the build context with a `.dockerignore`.

```sh
npx goverun deploy
```

Goverun checks access, forwards the user’s identity in `X-Goverun-User` and `X-Goverun-Email`, and logs each request. An app without a data contract receives no database credentials.

### Install the CLI

To use `goverun` directly, install the [npm package](https://www.npmjs.com/package/goverun) globally.

```sh
npm install -g goverun
```

[Deploy to Kubernetes](./deploy/onprem/README.md#deploy-an-app) · [Browse examples](#examples)

### Connect your ORM

To enforce row-level permissions, declare your tables and their `uuid` owner fields in [`manifest.json`](./next/manifest.json). Choose a unique lowercase `appId`. Connect to `DATABASE_URL`. Start a `READ COMMITTED` transaction and pass the `X-Goverun-Ticket` header as `$1` in your first statement.

```sql
SELECT pooled.bind($1)
```

Run your queries in that transaction. Each ticket covers one commit. Keep it on the server. See the [SQLAlchemy example](./tests/web/fixture/server.py) or the [Next.js transaction helper](./next/app/database.ts).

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
