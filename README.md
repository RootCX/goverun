# Goverun

**Run anything. Govern everything.**

Goverun is a self-hosted application server for internal apps and AI agents.

Give every team the freedom to build with the tools they choose, while keeping your organization in control of what runs on your infrastructure, who can access your data, and what AI agents can do on behalf of employees.

Enforce access policies across applications, data, and tools. Manage identities, delegate permissions, and audit who did what, when, and on whose behalf.

**Table of contents**

[Getting started](#getting-started) · [New app](#start-with-a-new-app) · [Existing app](#start-with-an-existing-app) · [How it works](#how-it-works) · [Permissions and audit logs](#permissions-and-audit-logs) · [Examples](#examples) · [For teams](#for-teams)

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

Already have a Goverun server? [Connect to your organization](#connect-to-your-organization).

To run Goverun locally, start Docker with Compose 2.33.1 or later. Keep ports `9100` and `9101` free. On Windows, use Docker Desktop in Linux container mode.

```sh
goverun up
```

Choose **Docker Compose**. Enter your organization name and email, then create a passkey in your browser.

## Start with a new app

Start with [Expenses](./examples/expenses), a working expense tracker built with Python and PostgreSQL.

- To try it, choose **Try a demo app**.
- To edit the code, choose **Finish setup** instead. Run `goverun example expenses` in your workspace to create an `expenses` folder and deploy the app locally.

Add a €42 train ticket, then follow the prompts to sign in as a second user in a private window. Give that user permission to submit a taxi receipt. Your train ticket stays private.

## Start with an existing app

Choose **Finish setup** to leave Goverun running. Install the Goverun skill for your coding agent.

```sh
goverun skill install
```

Open your project in a new session with your coding agent and paste this prompt.

```text
Use the Goverun skill to connect my existing app. Test it locally and show me who can read or change what.
```

Your agent prepares the Dockerfile, integrates Goverun sign-in and tests the app in a temporary environment. If you use PostgreSQL, the agent adapts your database code and proposes access rules based on your existing schema.

Review the changes and access rules. Once the checks pass, run `goverun guide`, choose **Deploy my app** and select your project folder.

## How it works

Goverun sits between your users and the apps you deploy. Your app handles business logic. Goverun Core checks who can use the app and what they can do. PostgreSQL enforces access to the data.

![Goverun connects internal apps and AI agents to databases, files, tools, and integrations.](./assets/goverun.svg)

Each app runs in its own container. When Core allows a request, it forwards the user’s identity and a short-lived ticket. Revoking access blocks the next request.

### Connect an assistant

Employees can connect an MCP client and grant access to the operations you publish. When an agent acts on an employee’s behalf, both the employee and every agent in the chain must have permission. Delegation can only narrow access.

## Permissions and audit logs

In the [Expenses demo](#start-with-a-new-app), give the second user read access. Replace `paul@example.com` with their email.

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

| Example | Stack | What to look for |
| --- | --- | --- |
| [Expenses](./examples/expenses) | Python and SQLAlchemy | Employees see only their own receipts. You can change their permissions while the app runs. |
| [Review Agent](./examples/onprem-governance/apps/review-agent) | TypeScript and Python | Goverun checks both the employee’s and the agent’s permissions before allowing a review. |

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
