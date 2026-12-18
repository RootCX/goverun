# Goverun CLI

Install the CLI package that matches your server. Use Node.js 22+. Local deployments also require Docker Compose 2.33.1+. Verify the installed version with `goverun --version`.

```sh
goverun demo
```

Submit a train ticket as Léa. Switch to Paul, change his permissions, and see what the Finance Agent can approve on his behalf. Inspect each result in the browser.

The playground runs locally with test accounts and sample data. Keep the link private. Run `goverun demo stop` to pause or `goverun demo reset` to erase the demo.

## Use your own app

With the matching [skill](https://github.com/RootCX/goverun/tree/main/skills/goverun) installed, open the project in Codex.

> $goverun connect my existing app to Goverun

Review the changes and run `goverun deploy`. The CLI starts the local server. You’ll need Bash, OpenSSL and free ports 9100 and 9101. The skill checks a fresh deployment in a temporary Docker project and removes it after the test.

For manual integration, `goverun check` tests startup. Run `goverun check --trial` from the app root to check the saved development link, deploy a temporary copy and verify access before and after sign-in. Use `--probe /books` if the app opens on a different GET route. Keep Docker and your development database running. The trial covers the first local deployment. Upgrades and company approvals require separate checks.

- `goverun init tasks` creates a Next.js task list. Open the terminal link to sign in as `dev@tasks.test`.
- `goverun deploy` deploys an existing app. Run it from a directory with a Dockerfile for an HTTP server listening on `0.0.0.0:8080`.

For PostgreSQL running in a local Compose service named `db`, run `goverun inspect --compose db --link` from the project directory. This uses the default database through its local socket. For a direct connection, install `psql` and set `GOVERUN_DEV_DATABASE_URL` to your migrated development database.

1. Run `goverun inspect` to draft or check `governance.json`. On numeric loopback addresses, `--link` saves the development URL including its password in a private user file outside the project. Remote deployments never read this link.
2. Review every table's scope and allowed fields. New policies distinguish UUID/text owners (`user`), linked integer owners (`mapped`), read-only catalogs (`shared`) and private children (`parent`). Existing version 1 policies still work.
3. Use the injected `DATABASE_URL` and schema from `GOVERUN_APP`. In a READ COMMITTED transaction bind `X-Goverun-Ticket` as a parameter to `SELECT pooled.bind($1)` before any business query. For mapped rows, call `SELECT rootcx_system.orm_customer_id($1)` with the app ID on that connection. A null result means no private customer access. Commit before sending the response.
4. Run `goverun deploy`. No development rows are copied. For an isolated shop demo, an operator can use `goverun seed --app shop FILE` with synthetic catalog or customer fixtures. Grant a fictional user access with `goverun access shop editor paul`, link customer 42 with `goverun link-user --app shop paul 42` and sign in with `goverun login shop paul`. In a company tenant identity links and row imports require separate authority.

See [Connect your ORM](https://github.com/RootCX/goverun#connect-your-orm).

## Inspect local apps

Run `goverun ps` to list running apps or `goverun ps -a` to include stopped apps. Status comes from Docker. Use `goverun describe` to check registration with Core, the active policy and PostgreSQL row security.

```sh
goverun describe shop
goverun access shop
goverun access shop --user dev
goverun audit shop --user dev --since 1h
goverun audit shop --denied
goverun audit shop --changes -n 10
goverun logs shop --tail 50 --follow
```

Omit the app name in its directory. Goverun uses the app ID in `governance.json` or `manifest.json`, then falls back to the directory name. Access listings show local test roles. A customer link is required for mapped rows. The deployed policy can further restrict a grant.

The local timeline shows recent events first. A committed change replaces its successful HTTP response. A denial by Goverun replaces the matching 401 or 403. Apps can return those codes themselves. Use `--requests` for HTTP responses or `--trace UUID` for the individual events in a request and its direct children. `--since` accepts minutes, hours or days. `--limit` accepts 1–200 events.

Use `--json` with `ps`, `describe`, `access` or `audit` for scripts. These views use local Docker access and read-only queries against the selected local project. The legacy `goverun audit shop --raw` output can include record titles. Keep it private.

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

`GOVERUN_SERVER` selects the target for sign-in and inspection. Company deployments and identity changes still require an explicit `--server`. Local role changes are unavailable while a company server is selected. Run `unset GOVERUN_SERVER` to return to local apps.

For automation, use `--token-file PATH` or `GOVERUN_TOKEN` with the intended server. See [company CLI permissions](https://github.com/RootCX/goverun/tree/main/deploy/onprem#company-cli) for live status and log access.

## Open a company app

With your company's matching CLI installed, use the Core address supplied by your platform team and the ID of an app you have permission to open.

```sh
goverun login --server https://core.example.com
goverun login shop --server https://core.example.com
```

The first command signs you in through your company provider and saves a private session for that Core. The second prints a one-time app link. Open it within 90 seconds and keep it out of chat and shared logs. To open another app, repeat the second command with its ID. Without `--server` or `GOVERUN_SERVER`, `goverun login shop` uses the local test environment.

## Check an audit trace

An auditor with `admin:audit.read` can use the same company sign-in to inspect up to 100 events at a time, oldest first.

```sh
goverun audit --server https://core.example.com --app shop
goverun audit --server https://core.example.com --app shop --trace "$TRACE"
```

Set `TRACE` to a trace UUID from the first result to include that request and its direct children in this app. For the next page, repeat the query with the printed `--after ID`. A `decision` describes an access check. A `write` confirms a committed change. Use `--json` for structured output. Pipes keep the existing JSON format. The JSON summary omits record contents and full permission snapshots. Keep the remaining identifiers private.

See the [examples](https://github.com/RootCX/goverun#examples) and the [Kubernetes guide](https://github.com/RootCX/goverun/tree/main/deploy/onprem).
