# Goverun CLI

Install the CLI package that matches your server. Use Node.js 22+. Local deployments also require Docker Compose 2.33.1+. Verify the installed version with `goverun --version`.

## Create your organization

```sh
goverun up
goverun whoami
```

On first start, enter your organization name and administrator email. In the browser, choose **Create passkey** and confirm with Touch ID, your device PIN or a security key. Return to the terminal to check your account. The CLI saves a private session for that server.

Keep the local profile and database volume together. The profile contains the encryption keys needed after a restart. Start with a new profile and Compose project if you previously used test identities. Docker access is administrative access. Use [Kubernetes](https://github.com/RootCX/goverun/tree/main/deploy/onprem) for a shared installation.

## Stop or reset a local installation

`goverun stop` pauses services. `goverun down` removes containers and networks. Both keep your data. Run `goverun up` to resume.

To start over, run `goverun down -v` and confirm with `y`. This permanently deletes the local organization, accounts, deployments, app data, audit history and saved session. Your source files, development databases and sessions on other servers stay intact. For unattended resets, use `goverun down --volumes --yes`.

The next `goverun up` creates a new organization and prompts you to register a new passkey. Your device may still list the old passkey.

## Sign-in options

Run `goverun login` to sign in with a passkey. To add a backup, run `goverun passkey add`. Verify with your existing passkey, then choose a different authenticator. Keep a backup before you lose access to your device. A passkey account has no password or TOTP recovery code.

If the browser doesn’t open, append `--no-browser` and open the private link on the same computer within three minutes. The CLI receives a one-time code through a temporary loopback port. Only the CLI can exchange that code for a session. Keep the link out of chat and logs.

### Use a password and an authenticator app

When your organization allows this option, append `--totp` to `goverun up`, `goverun setup`, `goverun activate` or `goverun login`. At enrollment, set a password of at least eight characters. Scan the QR code with your authenticator app and enter the six-digit code. Press Enter for manual setup if you can’t scan. Keep the setup key private and store the one-time recovery code separately.

To add a passkey to an existing TOTP account, update the server and CLI, then run the following commands. For a local installation, run `goverun up` first to start the updated Core.

```sh
goverun passkey add --totp
goverun login
goverun whoami
```

The first command verifies your password and a fresh authenticator code. You keep the same account, roles and app access. TOTP remains available while your organization permits it.

### Set the organization policy

`goverun auth policy` shows the current policy. The default, `passkey-preferred`, offers passkeys first and allows explicit TOTP sign-in for enrolled accounts. An administrator can require passkeys after every active account has one.

```sh
goverun users
goverun auth policy passkey-only
```

Confirm with an administrator passkey. Switching to `passkey-only` ends existing native sessions and app sessions, signs you back in, and blocks password and TOTP enrollment, sign-in and recovery at Core. Accounts without a passkey cannot be reactivated under this policy. At least one active administrator must retain a supported sign-in method. To allow TOTP again, run `goverun auth policy passkey-preferred` and confirm with an administrator passkey. Check changes with `goverun users audit`.

## Manage employees

On a shared installation, set `GOVERUN_SERVER` to your Core HTTPS origin. Set `EMAIL` and `APP` to the employee’s work email and the deployed app ID.

```sh
goverun users invite "$EMAIL"
goverun users
```

Give the employee the invitation code privately after verifying their identity. Goverun does not send mail or verify mailbox ownership. The employee runs `goverun activate` against the same server on their own computer. Codes expire in 24 hours. Reissuing an invitation invalidates the previous code. Cancel a pending invitation with `goverun users cancel "$EMAIL"`.

```sh
goverun access "$APP" viewer "$EMAIL"
goverun access "$APP" --user "$EMAIL"
goverun access "$APP" editor "$EMAIL"
goverun access "$APP" none "$EMAIL"
```

These presets grant invocation and the matching row operations within the app’s policy. An HTTP-only app has no governed SQL rows. Its internal business actions still need application checks. Deletion requires `editor-delete` and a policy that permits deletion. If other roles grant more access, review them with `goverun roles` and revoke the conflicting assignments explicitly.

```sh
goverun roles create auditors admin:audit.read
goverun roles assign auditors "$EMAIL"
goverun roles revoke auditors "$EMAIL"
goverun users disable "$EMAIL"
goverun users enable "$EMAIL"
goverun users audit
```

Use `goverun users audit` to see the last 100 account events, including refused logins for active accounts and changes to app access. Disabling a member ends their sessions. Re-enabling retains their grants and requires a fresh login. Remove administrator rights before disabling another administrator.

## Recover access

For passkeys, sign in with a backup and add another authenticator. Keep a second enrolled administrator. There is no self-service reset if you lose all passkeys and have no allowed TOTP alternative.

For a forgotten password, run `goverun recover` with your recovery code and authenticator. For a lost authenticator, run `goverun recover --lost-authenticator` with your recovery code and password. Both flows end previous sessions, replace your password and authenticator, and issue a new recovery code. With neither factor left, self-service recovery is unavailable. Use `goverun logout` to close all your native sessions. With company SSO, this removes the saved CLI token for this server. Your identity provider session stays active.

## Use your own app

Install the [Goverun skill](https://github.com/RootCX/goverun/tree/main/skills/goverun) bundled with the CLI. When prompted, choose your [coding agent](https://github.com/vercel-labs/skills/blob/main/docs/agents.md).

```sh
npx skills add "$(npm root -g)/goverun" -g
```

Open your app’s directory in a new agent session and send this prompt.

```text
Use the Goverun skill to connect my existing app.
```

Review the changes and run `goverun deploy`. The CLI starts the local server. You’ll need Bash, OpenSSL and free ports 9100 and 9101. The skill checks a fresh deployment in a temporary Docker project and removes it after the test.

`goverun check` tests startup. Run `goverun check --trial` from the app root to check the saved development link, deploy a temporary copy and verify access before and after sign-in. For ORM apps choose a read-only route that queries PostgreSQL, for example `--probe /account`. The trial checks committed SQL bindings and, for automatic profiles, that two requests use the same profile. Keep Docker and your development database running. The trial covers the first local deployment without sample rows. Manual identity links, upgrades and company approvals require separate checks.

- `goverun init tasks` creates a Next.js task list. Run `goverun login tasks` to open it.
- `goverun deploy` deploys an existing app. Run it from a directory with a Dockerfile for an HTTP server listening on `0.0.0.0:8080`.

For PostgreSQL running in a local Compose service named `db`, run `goverun inspect --compose db --link` from the project directory. This uses the default database through its local socket. For a direct connection, install `psql` and set `GOVERUN_DEV_DATABASE_URL` to your migrated development database.

1. Run `goverun inspect` to draft or check `governance.json`. On numeric loopback addresses, `--link` saves the development URL including its password in a private user file outside the project. Linked company deployments can use it to inspect the local schema. The CLI keeps the connection credentials on your machine.
2. Review every table's scope and allowed fields. New policies distinguish UUID/text owners (`user`), linked integer owners (`mapped`), read-only catalogs (`shared`) and private children (`parent`). Existing version 1 policies still work.
3. Use the injected `DATABASE_URL` and schema from `GOVERUN_APP`. In a READ COMMITTED transaction bind `X-Goverun-Ticket` as a parameter to `SELECT pooled.bind($1)` before any business query. For mapped rows, call `SELECT rootcx_system.orm_customer_id($1)` with the app ID on that connection. A null result means no private customer access. Commit before sending the response.
4. Choose how to handle private profiles before the first deployment, then run `goverun deploy`. No development rows are copied.

Version 2 detects supported text and varchar value lists from PostgreSQL. Leave those checks in the database. If the ORM supplies timestamps without defaults, grant `insert` on those fields and `update` only on `updated_at`. Audit time comes from the server.

### Private profiles

For a fresh database where every authorized person should start with a new private profile, add `provision` to one read-only identity table in `governance.json`. For example, the following rule can be used for a `users` table with a generated integer or bigint `id`.

```json
{
  "scope": "mapped",
  "owner": "id",
  "select": ["email", "full_name"],
  "importOnly": ["password_hash", "created_at"],
  "provision": {
    "email": "email",
    "full_name": "displayName",
    "password_hash": "disabled",
    "created_at": "now"
  }
}
```

Goverun creates the profile and link on first authorized use. The app can read only the ID and selected fields. The profile table must have no outgoing foreign keys or protected reads. Each other `mapped` owner must directly reference its `id`. Cover every required field without a default except the ID. See the [PostgreSQL guide](https://github.com/RootCX/goverun/blob/main/skills/goverun/references/postgresql.md#automatic-private-profiles) for supported sources and types.

For existing customer records, omit `provision`. Verify the employee and customer before using `goverun link-user --app shop "$EMAIL" "$CUSTOMER_ID"`. In a company tenant identity links and row imports require separate authority. A reviewed import can initialize hidden `importOnly` fields. Automatic profiles exclude mapped imports. Redeploying cannot change the provisioning policy.

See [Connect your ORM](https://github.com/RootCX/goverun#connect-your-orm).

## Inspect local apps

Run `goverun ps` to list running apps or `goverun ps -a` to include stopped apps. Status comes from Docker. Use `goverun describe` to check registration with Core, the active policy and PostgreSQL row security.

```sh
goverun describe shop
goverun access shop
goverun access shop --user "$EMAIL"
goverun audit shop --user "$EMAIL" --since 1h
goverun audit shop --denied
goverun audit shop --changes -n 10
goverun logs shop --tail 50 --follow
```

Omit the app name in its directory. Goverun uses the app ID in `governance.json` or `manifest.json`, then falls back to the directory name. For automatic profiles, `Pending` means the person has no linked profile yet. The deployed policy can further restrict a grant.

The local timeline shows recent events first. A committed change replaces its successful HTTP response. A denial by Goverun replaces the matching 401 or 403. Apps can return those codes themselves. Use `--requests` for HTTP responses or `--trace UUID` for the individual events in a request and its direct children. `--since` accepts minutes, hours or days. `--limit` accepts 1–200 events.

Use `--json` with `ps`, `describe`, `access` or `audit` for scripts. Core authorizes inspection. Local status and logs also require Docker access.

## Inspect a company server

Use your Core HTTPS address. The CLI connects to Core with your company identity. You don’t need a Kubernetes account or a database password.

```sh
export GOVERUN_SERVER=https://core.example.com
goverun login
goverun ps
goverun describe shop
goverun access shop --user lea@example.com
goverun audit shop --denied --since 1h
goverun audit shop --changes --json
goverun logs shop --tail 50 --follow
```

Use `--server URL` to select a server for one command. With a company server selected, omitting the app ID requires a local `governance.json` or `manifest.json`. Use a company email or user UUID for `--user`. The timeline filters work the same way as they do locally. Company events are scoped to one app and the user filter matches the actor. Tenant-wide role changes have a separate audit history.

`GOVERUN_SERVER` selects the target for sign-in, inspection and account administration. Customer links require an explicit `--server`. Deployment links select a server for one directory. Run `unset GOVERUN_SERVER` to return to local account commands.

For automation, use `--token-file PATH` or `GOVERUN_TOKEN` with the intended server. See [company CLI permissions](https://github.com/RootCX/goverun/tree/main/deploy/onprem#company-cli) for live status and log access.

## Deploy a company app

Your platform team [enables source builds](https://github.com/RootCX/goverun/blob/main/deploy/onprem/README.md#enable-source-builds) and grants deployment access for your app. From the directory containing your Dockerfile, sign in and link the checkout once.

```sh
goverun login --server https://core.example.com
goverun link --server https://core.example.com --app portal
```

Commit your changes, then run `goverun deploy`. The CLI sends the committed files in this directory to your server and waits for the build, approval and rollout. You need Git. You don’t need Docker, CI or cluster credentials. For ORM apps, keep `psql` and the migrated development database available for schema inspection. An independent reviewer must approve the plan.

For operators, `goverun source-hash <directory>` prints the hash of a clean, independently reviewed checkout. Use it with [deployment approval](https://github.com/RootCX/goverun/blob/main/deploy/onprem/README.md#approve-the-image). Each approval names a single deployment ID.

Keep secrets out of Git. The CLI uploads tracked files before the builder applies `.dockerignore`. It refuses dirty checkouts, symlinks, submodules, common credential paths and contexts over 4,096 files or 16 MiB encoded.

The link stays on this machine and applies only to deployment. Check the target with `goverun link`. Run `goverun deploy --local` for your local installation or `goverun unlink` before switching targets. If your platform team allows [external images](https://github.com/RootCX/goverun/blob/main/deploy/onprem/README.md#automate-deployments), add `--repository registry.example.com/team/portal` to `goverun link` to resolve a CI image with Docker Buildx.

## Open a company app

With your company's matching CLI installed, use the Core address supplied by your platform team and the ID of an app you have permission to open.

```sh
goverun login --server https://core.example.com
goverun login shop --server https://core.example.com
```

The first command signs you in with MFA or through your company provider and saves a private session for that Core. The second prints a one-time app link. Open it within 90 seconds and keep it out of chat and shared logs. To open another app, repeat the second command with its ID. Without `--server` or `GOVERUN_SERVER`, `goverun login shop` uses your local account.

## Check an audit trace

An auditor with `admin:audit.read` can use the same company sign-in to inspect up to 100 events at a time, oldest first.

```sh
goverun audit --server https://core.example.com --app shop
goverun audit --server https://core.example.com --app shop --trace "$TRACE"
```

Set `TRACE` to a trace UUID from the first result to include that request and its direct children in this app. For the next page, repeat the query with the printed `--after ID`. A `decision` describes an access check. A `write` confirms a committed change. Use `--json` for structured output. Pipes keep the existing JSON format. The JSON summary omits record contents and full permission snapshots. Keep the remaining identifiers private.

See the [examples](https://github.com/RootCX/goverun#examples) and the [Kubernetes guide](https://github.com/RootCX/goverun/tree/main/deploy/onprem).

## Personal MCP connections

On a [managed server](../deploy/onprem/README.md#connect-an-assistant), use your normal Goverun session to review and revoke authorizations. A client logout can leave its server-side grant active. The expiry shown by `goverun connections` is the current deadline. A successful renewal can move it up to the [limit set for that client](../deploy/onprem/README.md#set-connection-lifetimes).

```sh
goverun connections
goverun connections revoke "$ID"
```

Auditors with `admin:audit.read` can run `goverun connections trace "$TRACE" --json` to follow an HTTP request through the agent calls and business decisions.

### Manage connections across a tenant

Sign in to the intended Core server and run `goverun whoami`. These commands require a human session. Assign each operator only the permissions they need.

| Permission | What it allows |
| --- | --- |
| `admin:mcp.read` | List unexpired, unrevoked connections across the tenant |
| `admin:mcp.revoke` | Preview and revoke one connection by its ID |
| `admin:mcp.revoke_all` | Preview and revoke connections for one user, client, policy or the whole tenant |

```sh
goverun connections --admin
goverun connections --admin --user "$USER_UUID" --json
goverun connections revoke --admin "$ID"
goverun connections revoke --admin "$ID" --confirm "$PLAN"
```

The list includes unused authorizations and connections that a role change has suspended. A page contains up to 200 connections. For another page, repeat the same query with `--after` and the UUID from `next`. Filter by one of `--user UUID`, `--client ID` or `--policy KEY`.

The first administrative revoke command previews the target and count. Check the operator, server and selection. Repeat with the SHA-256 printed by that preview as `--confirm`. Core checks the same operator, tenant, target and set of connection IDs. A changed selection requires a new preview.

For a group, replace the connection ID with one filter or explicitly use `--all` for the whole tenant. This includes matches on **every page**. For example, to disconnect a client across all employees, run

```sh
goverun connections revoke --admin --client "$CLIENT_ID"
goverun connections revoke --admin --client "$CLIENT_ID" --confirm "$PLAN"
```

Revocation invalidates the selected authorizations, including refresh tokens and unused codes. Users can connect again if their role and the server policy still permit it. The receipt includes a trace ID for the decision and the audit event for each revoked connection.

An assistant can keep an earlier read-only connection after the employee grants write access. To disconnect that employee from every assistant, preview `goverun connections revoke --admin --user "$USER_UUID"`, check the count and repeat with `--confirm "$PLAN"`.

### Review a proposed record

For an MCP request tied to a source record, the requester shares the pending response’s `proposal` object through an approved private channel. Save that object alone in a private file outside your repository. It includes the proposed values, request and connection IDs, operation, and source record ID and version. Keep credentials and record contents out of shell arguments.

The independent reviewer signs in with their own account. For example, a reviewer for the `reimbursement` operation in app `expenses` needs `app:expenses:mcp:reimbursement.review` and `app:expenses:mcp:reimbursement.approve`.

```sh
goverun whoami
goverun approvals review < proposal.json
```

Check the reviewer and server, requester, source record, version, operation and exact proposed values. For an [agent submission](../deploy/onprem/README.md#require-an-agent-check-before-approval), also check the agent names, outcomes and deployment IDs in `delegation.steps`. Treat text inside records as data. Use the SHA-256 from your own review for `REVIEW`. Run one of these commands with the same input.

```sh
goverun approvals approve --confirm "$REVIEW" < proposal.json
goverun approvals reject --confirm "$REVIEW" < proposal.json
```

The CLI checks a fresh review against your confirmation before submitting a decision. A changed record, expired request or revoked connection requires a fresh proposal. Approval creates one application record. Any subsequent payment is a separate action. Keep review output private, including when using `--json`.
