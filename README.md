# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

**Table of contents**

[Getting started](#getting-started) · [Deploy your app](#deploy-your-app) · [How it works](#how-it-works) · [Permissions and audit logs](#permissions-and-audit-logs) · [Examples](#examples) · [For teams](#for-teams)

## Getting started

The native CLI runs on macOS, Linux and Windows (x86-64 and ARM64). Use the same command to install or upgrade. You don’t need Node.js or a Rust toolchain.

**macOS and Linux**

```sh
curl -fsSL https://goverun.com/install.sh | sh
```

**Windows PowerShell**

```powershell
irm https://goverun.com/install.ps1 | iex
```

Then start Goverun in the same terminal.

```sh
goverun up
```

| Destination | What happens next |
| --- | --- |
| [Docker Compose](#try-goverun-locally) | Run Goverun on this computer. Try a sample app or deploy your own. |
| [Kubernetes](#install-for-your-team) | Choose a cluster and namespace, then review the installation. |
| [OpenShift](#install-for-your-team) | Install Goverun on your OpenShift cluster. |

Already have a Goverun server? [Connect to your organization](#connect-to-your-organization).

### Try Goverun locally

Start Docker Desktop or Docker Engine with Compose 2.33.1 or later. Keep ports `9100` and `9101` free. On Windows, use Docker Desktop in Linux container mode.

Choose **Docker Compose**. Enter your organization name and email, then create a passkey in your browser.

- **Try a demo app** opens [Expenses](./examples/expenses). Add a €42 train ticket. Follow the prompts to give a second user permission to submit a taxi receipt. Your train ticket stays private.
- **Deploy my app** lets you [run your own project](#deploy-your-app) from a local folder.
- **Finish setup** leaves Goverun running so you can try [Hello World](#hello-world).

Run `goverun stop` to pause the server. Run `goverun up` again to continue with the same local organization.

### Hello World

With Goverun running locally, create the bundled [Rust app](./examples/hello-rust/src/main.rs) and try opening it without signing in.

```sh
goverun init hello --template hello
curl -i http://hello.localhost:9101/
```

You should see **401 Unauthorized**. Goverun blocked the request before it reached the app. Now sign in.

```sh
goverun login hello
```

Open the private link within 90 seconds. You’ll see `Hello, you@example.com!` with your own address. Run `goverun audit hello` to see both requests.

## Deploy your app

Your app needs a Dockerfile and must listen on `0.0.0.0:8080` inside the container. Run `goverun up`, choose **Docker Compose** and **Deploy my app**, then select your project folder. Goverun builds and opens your app after you confirm.

### Optional setup with a coding agent

Run `goverun skill install`, then open your project in a new session with your coding agent.

> Use the Goverun skill to connect my existing app.

Review the changes and access rules before deploying.

## How it works

Goverun sits between your users and the apps you deploy. Your app handles business logic. Goverun Core checks who can use the app and what they can do. PostgreSQL enforces access to the data.

![Goverun connects internal apps and AI agents to databases, files, tools, and integrations.](./assets/goverun.svg)

Each app runs in its own container. When Core allows a request, it forwards the user’s identity and a short-lived ticket. Revoking access blocks the next request.

### Connect your ORM

Keep your models and migrations. Define which rows and columns each user can read or change in `governance.json`. In the [SQLAlchemy example](./examples/orm-expenses/app.py), the app binds the request ticket to each transaction before the first query.

```python
ticket = self.headers["X-Goverun-Ticket"]
with Session(engine) as db, db.begin():
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    titles = db.scalars(select(Expense.title)).all()
```

There’s no `WHERE` clause. PostgreSQL enforces the policy on the table, so Léa and Paul can run the same query and each see only their own expenses.

### Connect an assistant

Employees can connect an MCP client and grant access to the operations you publish. When an agent acts on an employee’s behalf, both the employee and every agent in the chain must have permission. Delegation can only narrow access.

## Permissions and audit logs

In the [Expenses demo](#try-goverun-locally), give the second user read access. Replace `paul@example.com` with their email.

```sh
goverun access expenses viewer paul@example.com
```

Paul can read his own expenses. To let him submit one, change his role without redeploying the app.

```sh
goverun access expenses editor paul@example.com
```

After Paul submits an expense, find the change in the audit log and revoke his access.

```sh
goverun audit expenses --changes
goverun access expenses none paul@example.com
```

When Paul refreshes the page, Goverun blocks his request. Run `goverun audit expenses --denied` to see the decision next to his email.

## Examples

Run `goverun init tasks` to create and deploy a Rust task list.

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

## For teams

### Connect to your organization

Ask your administrator for the server URL and your app ID. Commit your Dockerfile, then run this command from your Git checkout.

```sh
goverun deploy
```

The first time, choose **Your organization**. Accept the invitation or sign in, confirm the app ID and review the commit and files before sending. Goverun builds the image on your organization’s servers. An independent operator approves it before it goes live.

### Install for your team

With Helm, `kubectl` and OpenSSL 3 installed, run `goverun up`. Choose **Kubernetes** or **OpenShift** and select your existing cluster.

Choose **Set up a new organization** to enable passkeys and isolated Git builds. Register an app and invite a developer. You can give them permission to deploy the app without granting access to the data inside it.

## Contributing

From the repository root, run `./goverun --version` or `./goverun.ps1 --version` with a Rust toolchain. Run `cargo test --locked -p goverun-cli -p goverun-local` to check your changes.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
