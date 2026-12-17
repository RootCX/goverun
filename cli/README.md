# Goverun CLI

Try Goverun locally with Node.js 22+ and Docker Compose 2.33.1+.

```sh
npx goverun demo
```

Submit a train ticket as Léa. Switch to Paul, change his permissions, and see what the Finance Agent can approve on his behalf. Inspect each result in the browser.

The playground runs locally with test accounts and sample data. Keep the link private. Run `npx goverun demo stop` to pause or `npx goverun demo reset` to erase the demo.

## Use your own app

You’ll also need Bash, OpenSSL and free ports 9100 and 9101.

- `npx goverun init tasks` creates a Next.js task list. Open the terminal link to sign in as `dev@tasks.test`.
- `npx goverun deploy` deploys an existing app. Run it from a directory with a Dockerfile for an HTTP server listening on `0.0.0.0:8080`.

For a PostgreSQL app, install `psql` and set `GOVERUN_DEV_DATABASE_URL` to your migrated development database. Run `npx goverun inspect` once, confirm the owner and allowed columns in `governance.json`, then run `npx goverun deploy`. Use `npx goverun inspect --link` to remember the development URL (including its password) for this app in a private user file outside the project. Only numeric loopback addresses are accepted for linking. Remote deployments never read this link. Use the injected `DATABASE_URL` and the schema in `GOVERUN_APP`. Start one READ COMMITTED transaction per request. Bind `X-Goverun-Ticket` as a parameter to `SELECT pooled.bind($1)` before querying, and commit before sending the response. No development data is copied. Use a separately approved import to transfer existing rows. See [Connect your ORM](https://github.com/RootCX/goverun#connect-your-orm).

See the [examples](https://github.com/RootCX/goverun#examples) and the [Kubernetes guide](https://github.com/RootCX/goverun/tree/main/deploy/onprem).
