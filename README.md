# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

[Governance model](./GOVERNANCE-MODEL.md) · [Getting started](#getting-started) · [Examples](#examples) · [Kubernetes](./deploy/onprem/README.md)

## Getting started

To run Goverun locally, you’ll need Node.js 22.20+, Bash, OpenSSL, and Docker with Compose 2.33.1+. Ports `9100` and `9101` must be free.

```sh
npm install -g goverun@0.3.0
goverun up
```

On first run, enter your organization name and administrator email. Create a passkey in your browser to sign in.

Try [Hello World](#hello-world) or [connect an existing app](#deploy-your-app).

### Hello World

The CLI includes a [Node.js app](./examples/hello/server.mjs) with no sign-in code. Deploy it, then try to open it anonymously.

```sh
goverun deploy "$(npm root -g)/goverun/templates/hello"
curl -i http://hello.localhost:9101/
```

You should see **401 Unauthorized**. Goverun blocked the request before it reached the app. Now sign in.

```sh
goverun login hello
```

Open the private link within 90 seconds. You’ll see `Hello, you@example.com!` with your own address. The app reads it from `X-Goverun-Email`.

Find both requests in the audit log.

```sh
goverun audit hello
```

```text
WHO              WHAT HAPPENED
you@example.com  Request completed
Anonymous        Denied by Goverun · Request
```

## Deploy your app

You can deploy an HTTP app in any language. With [Goverun running locally](#getting-started), use a coding agent that supports Agent Skills or [connect your app manually](#connect-manually).

Install the [Goverun skill](./skills/goverun/SKILL.md) bundled with the CLI. Choose Claude Code, Cursor, Codex, OpenCode, or [another supported agent](https://github.com/vercel-labs/skills/blob/main/docs/agents.md) when prompted.

```sh
npx skills add "$(npm root -g)/goverun" -g
```

Open your app’s directory in a new agent session and send this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Your agent adapts your app, deploys a temporary copy, and tests a route before and after sign-in. For PostgreSQL apps, it also checks that the database transaction uses the signed-in user’s identity.

Review the code and access rules. Once the checks pass, deploy from **your app’s directory**.

```sh
goverun deploy
goverun ps
```

Use the app ID from `goverun ps` to sign in. For an app called `expenses`, run `goverun login expenses`.

### Connect manually

1. Start your HTTP server on `0.0.0.0:8080` from a Dockerfile. It must start before connecting to PostgreSQL. Exclude secrets with `.dockerignore`.
2. Accept traffic only through Goverun. Read the verified user ID from `X-Goverun-User` and the email from `X-Goverun-Email`.
3. If your app uses PostgreSQL, [connect your ORM](#connect-your-orm) before deploying.

From your app directory, test sign-in and a request to `/`. Deploy if the check passes.

```sh
goverun check --trial && goverun deploy
```

### Connect your ORM

Keep your models. Run your migrations against a development PostgreSQL database. If it runs as a Compose service named `db`, inspect the schema from your app directory.

```sh
goverun inspect --compose db --link
```

[Review the access rules](./cli/README.md#use-your-own-app) in `governance.json`. For the `expenses` table, use `user` scope with `employee_id` as the owner. Allow reads on `title` and inserts on `employee_id` and `title`.

The first deployment creates empty tables. [Import existing data](./deploy/onprem/README.md#transfer-existing-rows) separately.

Use `DATABASE_URL` for the connection and `GOVERUN_APP` for the schema. Bind the request ticket once at the start of each `READ COMMITTED` transaction, as in this [SQLAlchemy app](./examples/orm-expenses/app.py).

```python
ticket = self.headers["X-Goverun-Ticket"]
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    titles = db.scalars(select(Expense.title)).all()
```

Léa and Paul can run this query on the same pooled connection. Each sees only their own expenses. PostgreSQL enforces the rule even without a `WHERE` clause.

After deploying `expenses`, check which column PostgreSQL uses to enforce row access.

```sh
goverun describe expenses
```

```text
TABLE     SCOPE     OWNER KEY    ROW SECURITY
expenses  Own rows  employee_id  Enforced
```

[Supported schemas](./skills/goverun/references/postgresql.md#preserve-the-existing-schema) · [App integration contract](./GOVERNANCE-MODEL.md#app-integration-contract)

## Permissions and audit logs

Suppose your team runs `expenses` on a [shared server](./cli/README.md#inspect-a-company-server). As an administrator, [invite Paul](./cli/README.md#manage-employees). Once he activates his account, grant him read access.

```sh
goverun access expenses viewer paul@example.com
```

Paul can read his own expenses. To let him submit one, change his role without redeploying the app.

```sh
goverun access expenses editor paul@example.com
```

After Paul submits an expense, find the record he created and revoke his access.

```sh
goverun audit expenses --changes
goverun access expenses none paul@example.com
```

When Paul refreshes the page, Goverun blocks his request. Check the audit log for `Denied by Goverun` next to his email.

```sh
goverun audit expenses --denied
```

## How it works

![Goverun checks requests from internal apps and AI agents before they reach databases, files, tools, and integrations.](./assets/goverun.svg)

A finance agent can approve expenses on behalf of Sarah, a manager. When Paul asks the same agent to approve an expense, Goverun denies the request because Paul lacks approval rights. Goverun checks the permissions of the user and [every agent in the chain](./deploy/onprem/README.md#agents-and-background-work).

The [governance model](./GOVERNANCE-MODEL.md) explains what Goverun enforces and where your app takes over.

## Examples

Run `goverun init tasks` to create and deploy a Next.js task list. Open it with `goverun login tasks`.

| App | Stack | What to look for |
| --- | --- | --- |
| [Task list](./next/app) | Next.js and Postgres.js | Server Actions |
| [Expenses](./examples/orm-expenses) | Python and SQLAlchemy | Private rows |
| [Purchase requests](./examples/onprem-governance/apps/procurement/pooled.mjs) | Node.js and Prisma | Connection pooling |
| [Support tickets](./examples/onprem-governance/apps/support/src/main/java/demo/Pooled.java) | Java and Hibernate | Transaction binding |
| [Review agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Delegated tool calls |

## Self-hosting

Docker Compose runs apps on an internal network. [Stop Goverun](./cli/README.md#stop-or-reset-a-local-installation) with `goverun down` and restart it with `goverun up`. Both commands keep your data.

For shared installations, [deploy on Kubernetes](./deploy/onprem/README.md) and manage access with the same CLI.

[CLI reference](./cli/README.md) · [Sign-in options](./cli/README.md#sign-in-options) · [Identity providers](./deploy/onprem/README.md#connect-your-identity-provider)

## Contributing

Run `node --test tests/distribution/checks.mjs` from the repository root. See the [release workflow](./.github/workflows/release.yml) for integration tests.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
