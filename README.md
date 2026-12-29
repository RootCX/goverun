# Goverun

**Run anything. Govern everything.**

Goverun is an open-source, self-hosted application server for internal apps and AI agents.

Give every team in your organization the freedom to build the internal tools they need and deploy the AI agents they choose, using any language, framework or AI coding assistant.

Your IT team sets the policies. Goverun enforces them across every application, agent and data access on your infrastructure.

## Features

- **Any stack.** Build new apps or bring existing ones.
- **Deployment control.** Teams build freely. IT decides what goes live.
- **Identity and access.** Manage users, roles and permissions across all apps and agents.
- **AI governance.** Agents can never exceed the permissions of the people they represent.
- **Human approval.** Require approval before agents perform sensitive actions.
- **Data security.** PostgreSQL enforces row and column permissions.
- **Isolation.** Control which services each application can reach.
- **Audit logs.** Track who did what, when, and on whose behalf.
- **Self-hosted.** Run on Docker Compose, Kubernetes or OpenShift.

**Table of contents**

[Getting started](#getting-started) · [New app](#start-with-a-new-app) · [Existing app](#start-with-an-existing-app) · [How it works](#how-it-works) · [Permissions and audit logs](#permissions-and-audit-logs) · [Examples](#examples) · [For teams](#for-teams)

## Getting started

Install or update the native CLI (x86-64 or ARM64). No Node.js or Rust required.

**macOS and Linux**

```sh
curl -fsSL https://goverun.com/install.sh | sh
```

**Windows PowerShell**

```powershell
irm https://goverun.com/install.ps1 | iex
```

Already have a Goverun server? [Connect to your organization](#connect-to-your-organization).

### Run locally

Start Docker with Compose 2.33.1 or later. Keep ports `9100` and `9101` free. On Windows, use Docker Desktop in Linux container mode.

```sh
goverun up
```

Choose **Docker Compose**. Enter your organization name and email, create a passkey in your browser, then return to the terminal.

## Start with a new app

Choose **Try a demo app** to run [Expenses](./examples/expenses). For an editable copy in `./expenses`, choose **Finish setup** instead and run `goverun example expenses`.

Add a €42 train ticket. Follow the prompts to sign in as a second user in a private window. You’ll see **No expenses yet.** Even with write access, the second user can’t see your ticket.

## Start with an existing app

Choose **Finish setup**, then install the Goverun skill for your coding agent.

```sh
goverun skill install
```

Open your project in a new agent session and paste this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Your agent prepares the Dockerfile and integrates Goverun sign-in. For PostgreSQL apps, it adapts your database code and proposes access rules based on your development schema.

Review the changes. Once the local tests pass, run `goverun guide`, choose **Deploy my app** and select your project folder.

## How it works

Goverun Core checks each request. If the user has access, Core sends their identity and a short-lived ticket to the app’s container.

![Goverun connects internal apps and AI agents to databases, files, tools, and integrations.](./assets/goverun.svg)

The [Expenses app](./examples/expenses/app.py) passes that ticket to PostgreSQL at the start of each transaction. Its query has no `WHERE` clause, yet PostgreSQL returns only the signed-in employee’s receipts.

Employees choose which tools their MCP client can call. For delegated calls, Core checks the permissions of the employee and every agent in the chain.

## Permissions and audit logs

The [Expenses demo](#start-with-a-new-app) changes permissions without redeploying the app. To try it manually, replace `paul@example.com` with your second email address.

| Run as administrator | Try in the private window |
| --- | --- |
| `goverun access expenses viewer paul@example.com` | Add a taxi receipt. You’ll see **Permission denied.** |
| `goverun access expenses editor paul@example.com` | Try again. The receipt appears in your list. |
| `goverun access expenses none paul@example.com` | Refresh the page. Goverun blocks the request. |

Check the audit log for committed changes and denied requests.

```sh
goverun audit expenses --changes
goverun audit expenses --denied
```

## Examples

| Example | Stack | What to look for |
| --- | --- | --- |
| [Expenses](./examples/expenses) | Python and SQLAlchemy | [manifest.json](./examples/expenses/manifest.json) defines ownership through `employee_id`. |
| [Review Agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | The audit log records who requested the review and which agent ran it. |

## For teams

### Connect to your organization

Ask your administrator for the server URL and app ID. Commit your Dockerfile, then deploy from a clean Git checkout.

```sh
goverun deploy
```

On first use, choose **Your organization**. Sign in or accept your invitation, then confirm the app ID. Review the commit and files before uploading them. Goverun builds the image on your server. A separate operator must approve it before deployment.

### Install for your team

Install Helm, `kubectl` and OpenSSL 3. Run `goverun up`, choose **Kubernetes** or **OpenShift** and select your cluster.

Choose **Set up a new organization** for passkeys and isolated Git builds. Register an app and invite a developer. You can grant deployment rights without granting access to the app’s data.

## Contributing

With Rust installed, run `./goverun --version` or `./goverun.ps1 --version` from the repository root. Test your changes with `cargo test --locked -p goverun-cli -p goverun-local`.

## License

[Apache License 2.0](./LICENSE.md) © 2026 RootCX SRL.
