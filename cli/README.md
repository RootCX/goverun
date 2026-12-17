# Goverun CLI

Run Goverun locally and deploy internal apps with Docker Compose 2.33.1 or later.
Requires Node.js 22+, Bash and OpenSSL.

```sh
npx goverun init tasks
```

Open the link printed by the CLI. To deploy an existing HTTP server, run
`npx goverun deploy` in the directory containing its Dockerfile. Listen on port 8080.

For a PostgreSQL app, install `psql` and set `GOVERUN_DEV_DATABASE_URL` to your migrated development database. Run `goverun inspect` once, confirm the owner and allowed columns in `governance.json`, then run `goverun deploy`. Use `goverun inspect --link` to remember the development URL (including its password) for this app in a private user file outside the project. Only numeric loopback addresses are accepted for linking. Remote deployments never read this link. Bind the request ticket in every ORM transaction. See [Connect your ORM](https://github.com/RootCX/goverun#connect-your-orm).

See the [examples](https://github.com/RootCX/goverun#examples) and the [Kubernetes guide](https://github.com/RootCX/goverun/tree/main/deploy/onprem).
