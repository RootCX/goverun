# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

[Governance model](./GOVERNANCE-MODEL.md) · [Getting started](#getting-started) · [How it works](#how-it-works) · [Examples](#examples) · [Install for your team](#install-for-your-team)

## Getting started

Run the CLI with Node.js 22.20 or later.

```sh
npx goverun
```

| Choose | What happens next |
| --- | --- |
| [Try Goverun locally](#try-goverun-locally) | Use Docker Compose to try Expenses or deploy your own app. |
| [Connect to your organization](#connect-to-your-organization) | Sign in to your company server and deploy a Git commit. |
| [Install Goverun for your team](#install-for-your-team) | Use Helm on an existing Kubernetes or OpenShift cluster. |

### Try Goverun locally

Goverun runs locally on macOS, Linux, and [Windows](./cli/README.md#create-your-organization). On Windows, use Docker Desktop in Linux container mode.

Start Docker Desktop or Docker Engine with Compose 2.33.1+ and keep ports `9100` and `9101` free. Name your organization, enter your email and create a passkey in your browser.

Choose **Explore governance** to deploy [Expenses](./examples/expenses), a Python app built with SQLAlchemy. Add a receipt. Open a second account in a private window and try to submit another receipt with read-only access. Grant write access, retry and check the audit log. The app keeps running throughout.

Choose **Deploy an existing app** to test a project in a temporary Docker environment. Goverun asks before deploying it locally. Run `npx goverun guide` to return to this menu.

### Connect to your organization

Already have a Goverun server? Ask your administrator for its URL and your app ID. Commit a Dockerfile that starts your app on `0.0.0.0:8080`. From your Git checkout, run one command.

```sh
npx goverun deploy
```

The first time, choose **Your organization**. Sign in or accept an invitation, confirm the app ID and review the destination before sending code. Goverun remembers the link on this computer. Run the same command for the next commit.

Goverun builds the image on your cluster. A [separate operator](./deploy/onprem/README.md#approve-the-image) verifies the source and approves the image before it goes live. You don’t need Docker, CI or cluster credentials. [ORM apps](./deploy/onprem/README.md#review-an-orm-deployment) also need a migrated development database and an independent review.

### Hello World

To try the bundled [Node.js app](./examples/hello/server.mjs) with no sign-in code, install the CLI globally and start your local server. If prompted, choose **Finish setup**.

```sh
npm install -g goverun@0.5.0
goverun up
goverun deploy --local "$(npm root -g)/goverun/templates/hello"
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

You can deploy an HTTP app in any language. For a [company deployment](#install-for-your-team), use a linked checkout. To try it locally, [start Goverun](#getting-started) before connecting your project.

Install the CLI and the [Goverun skill](./skills/goverun/SKILL.md) bundled with the CLI. When prompted, choose your [coding agent](https://github.com/vercel-labs/skills/blob/main/docs/agents.md).

```sh
npm install -g goverun@0.5.0
npx skills add "$(npm root -g)/goverun" -g
```

Open your app’s directory in a new agent session and send this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Your agent adapts your app. For a local trial, it deploys a temporary copy using Docker. It checks that Goverun blocks anonymous requests and that a signed-in user can open the same page. For PostgreSQL apps, it also checks that the database transaction runs under that user’s identity.

Review the code and access rules. For a company server, follow [Deploy from your checkout](./deploy/onprem/README.md#deploy-from-your-checkout). For a local installation, run these commands from **your app’s directory** once the checks pass.

```sh
goverun deploy --local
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

Employees can use [supported MCP clients](./deploy/onprem/README.md#supported-mcp-clients) to work with their own records. Each employee signs in to Goverun and grants access to the operations you publish. Core checks their permissions on every call.

You can [require a second person to approve a request](./cli/README.md#review-a-proposed-record) before Core writes the record. If the record changes or the employee loses access, the approval no longer applies.

For a policy check, you can also [host a company agent](./deploy/onprem/README.md#host-an-agent-on-the-cluster). Core calls the approved deployment, checks each delegation and runs the tools on the employee’s behalf.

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

Suppose your team runs `expenses` on a [shared server](./cli/README.md#inspect-a-company-server). Set `GOVERUN_SERVER` to the server URL for these commands. As an administrator, [invite Paul](./cli/README.md#manage-employees). Once he activates his account, grant him read access.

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

Run `goverun example expenses` to explore permissions with a Python app. To start with a Next.js task list, run `goverun init tasks`.

| App | Stack | What to look for |
| --- | --- | --- |
| [Task list](./next/app) | Next.js and Postgres.js | Server Actions |
| [Expenses](./examples/expenses) | Python and SQLAlchemy | Private rows and live permission changes |
| [Existing expense schema](./examples/orm-expenses) | Python and SQLAlchemy | ORM migrations |
| [Purchase requests](./examples/onprem-governance/apps/procurement/pooled.mjs) | Node.js and Prisma | Connection pooling |
| [Support tickets](./examples/onprem-governance/apps/support/src/main/java/demo/Pooled.java) | Java and Hibernate | Transaction binding |
| [Review agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Delegated tool calls |

## Self-hosting

### Docker Compose

Run `goverun up` for local development. Stop with `goverun down` and restart with `goverun up`. Both commands keep your data.

### Install for your team

Run `npx goverun` and choose **Install Goverun for your team**. The guide installs one Helm chart on your existing [Kubernetes](./deploy/onprem/README.md#guided-installation) or [OpenShift](./deploy/onprem/README.md#build-on-the-same-openshift-cluster) cluster.

Choose **Set up a new organization** to enable passkeys and isolated Git builds. Create your administrator passkey, register an app and invite a developer. Once they activate their account, grant them permission to deploy that app.

The developer runs `goverun deploy` from Git. Goverun builds the image on your infrastructure. An operator [approves the source and image](./deploy/onprem/README.md#approve-the-image) before the app goes live. [App access](./deploy/onprem/README.md#grant-access) stays separate.

Already manage deployments with Helm? Choose **Use a Helm values file** on an existing cluster or [install the chart directly](./deploy/onprem/README.md#install-and-verify).

[CLI reference](./cli/README.md) · [Sign-in options](./cli/README.md#sign-in-options) · [Identity providers](./deploy/onprem/README.md#connect-your-identity-provider)

## Contributing

From the repository root, install the CLI dependencies with `npm ci --prefix cli --ignore-scripts` and run `node --test tests/distribution/checks.mjs`. See the [release workflow](./.github/workflows/release.yml) for integration tests.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
