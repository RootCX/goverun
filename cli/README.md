# Goverun CLI

Run Goverun locally and deploy internal apps with Docker Compose 2.33.1 or later.
Requires Node.js 22+, Bash and OpenSSL.

```sh
npm install -g https://github.com/RootCX/goverun/releases/download/v0.1.0/goverun-cli-0.1.0.tgz
goverun init tasks
```

Open the link printed by the CLI. To deploy an existing HTTP server, run
`goverun deploy` in the directory containing its Dockerfile. Listen on port 8080.

See the [examples](https://github.com/RootCX/goverun#examples) and the [Kubernetes guide](https://github.com/RootCX/goverun/tree/main/deploy/onprem).
