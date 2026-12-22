# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

[Governance model](./GOVERNANCE-MODEL.md) · [Getting started](#getting-started) · [How it works](#how-it-works) · [Examples](#examples) · [Kubernetes and OpenShift](#kubernetes-and-openshift)

## Getting started

To run Goverun locally, you’ll need Node.js 22.20+, Bash, OpenSSL, and Docker with Compose 2.33.1+. Ports `9100` and `9101` must be free.

```sh
npm install -g goverun@0.3.2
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

You can deploy an HTTP app in any language. For a [company deployment](#kubernetes-and-openshift), use a linked checkout. To try it locally, [start Goverun](#getting-started) before connecting your project.

Install the [Goverun skill](./skills/goverun/SKILL.md) bundled with the CLI. Choose Claude Code, Cursor, Codex, OpenCode, or [another supported agent](https://github.com/vercel-labs/skills/blob/main/docs/agents.md) when prompted.

```sh
npx skills add "$(npm root -g)/goverun" -g
```

Open your app’s directory in a new agent session and send this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Your agent adapts your app. For a local trial, it deploys a temporary copy using Docker. It checks that Goverun blocks anonymous requests and that a signed-in user can open the same page. For PostgreSQL apps, it also checks that the database transaction runs under that user’s identity.

Review the code and access rules. For a company server, follow [Deploy from your checkout](./deploy/onprem/README.md#deploy-from-your-checkout). For a local installation, run these commands from **your app’s directory** once the checks pass.

```sh
goverun deploy
goverun ps
```

Use the app ID from `goverun ps` to sign in. For an app called `expenses`, run `goverun login expenses`.

## How it works

Goverun sits between your users and the apps you deploy. Your app handles business logic. Goverun Core checks who can use the app and what they can do. PostgreSQL enforces access to the data.

![Goverun connects internal apps and AI agents to databases, files, tools, and integrations.](./assets/goverun.svg)

1. **Deployment.** Goverun runs each app in its own container. On Kubernetes, Goverun can build your app from source in a separate namespace. The operator deploys the approved image in the tenant’s namespace. Users share the app’s pods. Network policies limit which services those pods can reach.
2. **Identity.** Core authenticates each request and checks the caller’s roles. If the caller has access, Core forwards their identity and a short-lived ticket to the app. Revoking access blocks the next request.
3. **Data access.** Your app binds the ticket to each transaction through a local SQL connector. PostgreSQL enforces row and column permissions on governed tables, even when a query omits a filter. The next transaction needs its own ticket binding, even on a reused connection.
4. **Delegation.** Core checks permissions for files, tools, and workflows. When an agent acts on a user’s behalf, both the user and every agent in the chain must have permission. Delegation can only narrow access.
5. **Audit.** A trace ID links requests to access decisions and committed changes. PostgreSQL writes the audit entry in the same transaction as the tracked change. If the transaction rolls back, so does the entry.

The [governance model](./GOVERNANCE-MODEL.md) explains how to protect individual reads, restrict transfers, and [handle data once it reaches your app](./GOVERNANCE-MODEL.md#trust-boundaries).

### Connect an assistant

Employees [connect their assistant](./deploy/onprem/README.md#connect-an-assistant) over MCP and sign in to Goverun. Core checks each tool call against the employee’s permissions and the access they granted to that assistant. You can [require independent approval](./cli/README.md#review-a-proposed-record) before a request creates a record.

For tasks that need a company agent, [authorize a compatible service](./deploy/onprem/README.md#run-a-delegated-task) or [host it on your cluster](./deploy/onprem/README.md#host-an-agent-on-the-cluster). Core keeps the employee’s identity, checks every delegation and executes the approved tools.

### Connect your ORM

Keep your models and migrations. Goverun reads the schema from your development database. `governance.json` defines which rows and columns each user can read or change. The first deployment creates empty tables. [Import existing data](./deploy/onprem/README.md#transfer-existing-rows) separately.

In the [SQLAlchemy example](./examples/orm-expenses/app.py), each expense belongs to an employee. The app binds the request ticket once, before the first query.

```python
ticket = self.headers["X-Goverun-Ticket"]
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    titles = db.scalars(select(Expense.title)).all()
```

There’s no `WHERE` clause. Léa and Paul can run the same query on the same pooled connection and each see only their own expenses. Check the policy on the deployed table.

```sh
goverun describe expenses
```

```text
TABLE     SCOPE     OWNER KEY    ROW SECURITY
expenses  Own rows  employee_id  Enforced
```

[ORM setup](./cli/README.md#use-your-own-app) · [Supported schemas](./skills/goverun/references/postgresql.md#preserve-the-existing-schema) · [App integration contract](./GOVERNANCE-MODEL.md#app-integration-contract)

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

### Docker Compose

Run `goverun up` for local development. Stop with `goverun down` and restart with `goverun up`. Both commands keep your data.

### Kubernetes and OpenShift

Install [one Helm chart](./deploy/onprem/README.md#install-a-tenant) on Kubernetes or OpenShift. Developers run `goverun deploy` from their checkout. Goverun builds the image in an isolated Job and waits for approval before publishing it. On OpenShift, use [Kata on the same cluster](./deploy/onprem/README.md#build-on-the-same-openshift-cluster) or a [separate build cluster](./deploy/onprem/README.md#separate-build-cluster).

[Prepare the namespace and HTTPS settings](./deploy/onprem/README.md#prepare-the-namespace), [choose an isolation profile](./deploy/onprem/README.md#choose-an-isolation-profile) and [enable source builds](./deploy/onprem/README.md#enable-source-builds) in `tenant.yaml`. Replace `onprem` and `tenant-a` with your context and namespace.

```sh
helm upgrade --install goverun oci://ghcr.io/rootcx/charts/goverun \
  --version "$(goverun --version)" --kube-context onprem --namespace tenant-a \
  --values tenant.yaml --wait --timeout 10m
```

In your app’s Git checkout, sign in and [link the directory](./deploy/onprem/README.md#deploy-from-your-checkout) once. Replace `portal` with the app ID your platform team gave you.

```sh
goverun login --server https://core.example.com
goverun link --server https://core.example.com --app portal
```

Commit your changes, including your Dockerfile. For each deployment, run one command.

```sh
goverun deploy
```

Goverun checks your permissions, builds the image in an isolated Job and waits for your platform team to approve this deployment and its exact image. You don’t need Docker, a CI pipeline or Kubernetes credentials. [ORM deployments](./deploy/onprem/README.md#review-an-orm-deployment) also require a migrated development database, `psql` and independent review.

[CLI reference](./cli/README.md) · [Sign-in options](./cli/README.md#sign-in-options) · [Identity providers](./deploy/onprem/README.md#connect-your-identity-provider)

## Contributing

Run `node --test tests/distribution/checks.mjs` from the repository root. See the [release workflow](./.github/workflows/release.yml) for integration tests.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
