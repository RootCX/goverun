# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

[Governance model](./GOVERNANCE-MODEL.md) · [Getting started](#getting-started) · [How it works](#how-it-works) · [Examples](#examples) · [Install for your team](#install-for-your-team)

## Getting started

The native CLI targets macOS, Linux and Windows on x86-64 and ARM64. You can install the precompiled executable without Node.js or a Rust toolchain.

**macOS and Linux**

```sh
curl -fsSL https://goverun.com/install.sh | sh
```

**Windows PowerShell**

```powershell
irm https://goverun.com/install.ps1 | iex
```

<details>
<summary>Install directly from GitHub Releases</summary>

Use these commands in automation to check that the installer download completed before running it. A shell pipeline can hide an initial curl failure.

**macOS and Linux**

```sh
goverun_install=$(curl -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.sh) && sh -c "$goverun_install"
```

**Windows PowerShell**

```powershell
$script = curl.exe -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.ps1 | Out-String; if ($LASTEXITCODE -ne 0) { throw 'Download failed' }; & ([scriptblock]::Create($script))
```

</details>

The `goverun.com` commands let you use `goverun` in the same terminal. On macOS and Linux, installing in `/usr/local/bin` may require an administrator password. [Install and upgrade details](./cli/README.md#install-or-upgrade).

Run `goverun up` and choose where Goverun should run.

| Destination | What happens next |
| --- | --- |
| [Docker Compose](#try-goverun-locally) | Run Goverun on this computer. Try a sample app or deploy your own. |
| [Kubernetes](#install-for-your-team) | Choose a cluster and namespace, then review the Helm installation. |
| [OpenShift](#install-for-your-team) | Review the Helm installation with OpenShift networking and security settings. |

### Try Goverun locally

Goverun runs locally on macOS, Linux, and [Windows](./cli/README.md#create-your-organization). On Windows, use Docker Desktop in Linux container mode.

Start Docker Desktop or Docker Engine with Compose 2.33.1+ and keep ports `9100` and `9101` free. Name your organization, enter your email and create a passkey in your browser.

- **Try a demo app** opens a sample expense tracker built with Python and PostgreSQL. Add a receipt. Give a second user read-only access, try to save a receipt, then grant write access and retry. Revoke access and review the audit log.
- **Deploy my app** asks for the folder containing your Dockerfile. Your app must listen on `0.0.0.0:8080` in the container. Confirm the local deployment and open the app with your account.

Run `goverun up` again to continue with the same local organization.

### Connect to your organization

Already have a Goverun server? Ask your administrator for its URL and your app ID. Commit a Dockerfile that starts your app on `0.0.0.0:8080`. From your Git checkout, run one command.

```sh
goverun deploy
```

The first time, choose **Your organization**. Accept the invitation or sign in, confirm the app ID and review the server, commit and files before sending. If interrupted, run `goverun deploy` again from the same directory to follow the original request. [See how tracking works](./cli/README.md#deploy-a-company-app).

Goverun builds the image on your cluster. A [separate operator](./deploy/onprem/README.md#approve-the-image) verifies the source and approves the image before it goes live. You don’t need Docker, CI or cluster credentials. [ORM apps](./deploy/onprem/README.md#review-an-orm-deployment) also need a migrated development database and an independent review.

### Hello World

To try the bundled [Rust app](./examples/hello-rust/src/main.rs), start your local server and choose **Docker Compose**, then **Finish setup**. Run the next commands in a directory where you can create a new `hello` folder.

```sh
goverun up
goverun init hello --template hello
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

Run `goverun up`, choose **Docker Compose** and **Deploy my app**, then select your project folder. Goverun builds your Dockerfile and opens your app after you confirm. For a [company deployment](#connect-to-your-organization), use a linked checkout.

### Optional setup with a coding agent

Install the bundled [Goverun skill](./skills/goverun/SKILL.md) into a new `~/.agents/skills/goverun` directory. For an agent with a different skills folder, pass a new destination directory to the command.

```sh
goverun skill install
```

Open your app’s directory in a new agent session and send this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Your agent adapts your app. For a local trial, it deploys a temporary copy using Docker. It checks that Goverun blocks anonymous requests and that a signed-in user can open the same page. For PostgreSQL apps, it also checks that the database transaction runs under that user’s identity.

Review the code and access rules. Choose **Deploy my app** in the local setup menu or [deploy from your checkout](./deploy/onprem/README.md#deploy-from-your-checkout) to a company server.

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

Choose **Docker Compose** and **Try a demo app** in `goverun up` to explore permissions with a Python app. Run `goverun init tasks` to create and deploy a Rust task list. To copy the optional Next.js app, run `goverun create tasks --template next`. Its dependencies run in its own container.

| App | Stack | What to look for |
| --- | --- | --- |
| [Task list](./examples/tasks) | Rust and PostgreSQL | Server rendering and private rows |
| [Static task list](./examples/static) | HTML and a Rust API | The browser loads each user's tasks on the app's own domain |
| [Next.js task list](./next/app) | Next.js and Postgres.js | Server Actions |
| [Expenses](./examples/expenses) | Python and SQLAlchemy | Private rows and live permission changes |
| [Existing expense schema](./examples/orm-expenses) | Python and SQLAlchemy | ORM migrations |
| [Purchase requests](./examples/onprem-governance/apps/procurement/pooled.mjs) | Node.js and Prisma | Connection pooling |
| [Support tickets](./examples/onprem-governance/apps/support/src/main/java/demo/Pooled.java) | Java and Hibernate | Transaction binding |
| [Review agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Delegated tool calls |

## Self-hosting

### Docker Compose

Run `goverun up` for local development. Stop with `goverun down` and restart with `goverun up`. Both commands keep your data.

### Install for your team

Run `goverun up` and choose **Kubernetes** or **OpenShift**. The guide installs one Helm chart on your existing [Kubernetes](./deploy/onprem/README.md#guided-installation) or [OpenShift](./deploy/onprem/README.md#build-on-the-same-openshift-cluster) cluster.

Choose **Set up a new organization** to enable passkeys and isolated Git builds. Create your administrator passkey, register an app and invite a developer. Once they activate their account, grant them permission to deploy that app.

The developer runs `goverun deploy` from Git. Goverun builds the image on your infrastructure. An operator [approves the source and image](./deploy/onprem/README.md#approve-the-image) before the app goes live. [App access](./deploy/onprem/README.md#grant-access) stays separate.

Already manage deployments with Helm? Choose **Use a Helm values file** on an existing cluster or [install the chart directly](./deploy/onprem/README.md#install-and-verify).

[CLI reference](./cli/README.md) · [Sign-in options](./cli/README.md#sign-in-options) · [Identity providers](./deploy/onprem/README.md#connect-your-identity-provider)

## Contributing

From the repository root, run `./goverun --version` or `./goverun.ps1 --version` with a Rust toolchain. Run `cargo test --locked -p goverun-cli -p goverun-local`. See the [developer guide](./crates/goverun-cli/README.md) for integration tests and the [release workflow](./.github/workflows/release.yml) for distribution.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
