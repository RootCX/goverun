# Deploy Goverun on Kubernetes

Run one tenant per namespace. Each app has its own Kubernetes Deployment. Its users share a pod and a database connection pool. Add replicas for availability as needed.

[Try Docker Compose](../../README.md#getting-started) · [Test on kind](#test-on-kind) · [Install a tenant](#install-a-tenant) · [Deploy an app](#deploy-an-app) · [Back up and restore](#back-up-and-restore)

```mermaid
flowchart LR
    U["Employee or service account"] -->|HTTPS| C["Goverun Core"]
    E["Agents, jobs and webhooks"] --> C
    C -->|mTLS and request ticket| A["App pod · HTTP server and ORM"]
    A -->|Transaction| B["Local SQL connector"]
    B -->|mTLS and app role| G["Tenant SQL gateway"]
    G -->|TLS| P["PostgreSQL · row policies and audit"]
    A -->|mTLS and delegation| C
    C -->|Files, tools and workflows| P
```

| Profile | Core | PostgreSQL 16 | Backup |
| --- | --- | --- | --- |
| Base | One pod with persistent storage | One instance | Cold snapshot of both volumes |
| Replicated | Two pods with ephemeral workspaces | Three CloudNativePG instances on separate nodes | Online logical snapshot |

Both profiles use PgBouncer, pg_cron and pgmq. The CLI, Helm releases and some API paths keep their `rootcx` names.

## Test on kind

Run either suite from the repository root with a local Docker socket, kind, Helm, kubectl compatible with Kubernetes 1.36, Rust, Python 3.11+, Node.js, npm, curl and OpenSSL 3. Use a fresh output path for each run.

```bash
out=$(mktemp -d)
bash deploy/onprem/qualify-local.sh "$out/base.json"
bash deploy/onprem/qualify-enterprise.sh "$out/replicated"
```

Each suite builds images, creates a disposable cluster, deploys two tenants, tests recovery and deletes the cluster. The base suite saves its report and Helm packages. The replicated suite uses synthetic accounts, a local OIDC provider, Traefik, Chromium, a deterministic agent and three ORMs. It tests a five-minute web load, 280 concurrent requests to one Core, loss of a Core pod, an app pod and the PostgreSQL primary, and a restore into a fresh namespace.

Verify the replicated report offline. Runs longer than ten minutes also renew sessions halfway through. For a 15-minute run, set `GOVERUN_SOAK_SECONDS=900` before running the suite and replace `300` with `900` below.

```bash
(cd "$out/replicated" && shasum -a 256 -c SHA256SUMS)
python3 -B deploy/onprem/tests/enterprise/verify_results.py "$out/replicated" 300
```

A single host can exercise failover paths. Test site loss and capacity on your own infrastructure.

## Install a tenant

Choose a cluster with a CNI that enforces NetworkPolicies and a StorageClass for persistent ReadWriteOnce volumes. The replicated profile requires at least three worker nodes and [CloudNativePG](https://cloudnative-pg.io/docs/1.29/installation_upgrade/). The local suite uses version 1.29.3.

Core holds superuser privileges in the tenant’s dedicated database. Restrict changes to pods, images, Secrets, labels and NetworkPolicies to platform administrators. Workloads receive neither a kubeconfig nor a ServiceAccount token. Review code that handles user data. An app can keep data in memory across requests. Row policies apply to managed tables. External stores and app caches need separate controls.

### Build the operator CLI and images

Run these commands from the repository root in Bash. Choose a registry and a unique image tag. Configure your cluster to pull from that registry.

```bash
cargo build --locked -p rootcx-cli --bin rootcx
helm package deploy/onprem/chart deploy/onprem/workload deploy/onprem/database
registry=registry.example.org/goverun
tag=$(git rev-parse HEAD)
docker build -t "$registry/core:$tag" .
docker build -t "$registry/connector:$tag" deploy/onprem/connector
docker push "$registry/core:$tag"
docker push "$registry/connector:$tag"
```

Save the digests from the registry. Pin images by digest in your values files. Reserve `localImages` for development.

### Select the cluster

Set the kubeconfig, context and tenant namespace explicitly. The CLI uses Python 3, Helm and kubectl.

```bash
conf=/secure/kubeconfig
ctx=onprem
ns=tenant-a
k=(kubectl --kubeconfig "$conf" --context "$ctx" -n "$ns")
h=(helm --kubeconfig "$conf" --kube-context "$ctx" -n "$ns")
op=(./target/debug/rootcx onprem --kubeconfig "$conf" --context "$ctx" --namespace "$ns")
"${k[@]}" create namespace "$ns"
"${k[@]}" label namespace "$ns" pod-security.kubernetes.io/enforce=restricted
```

### Prepare credentials

Use a separate certificate authority (CA) per tenant. Keep its private key in your PKI. Use PEM files with `ca.crt`, `tls.crt` and `tls.key` for TLS Secrets unless specified below. In DNS names and Secret names, replace underscores in app IDs with hyphens.

| Secret | Contents |
| --- | --- |
| `database` | `password` with 32 random bytes encoded as hex. For CloudNativePG, use type `kubernetes.io/basic-auth` and add `username=rootcx`. |
| `core-keys` | `master` with 32 random bytes encoded as hex for the vault. Generate an independent `jwt` secret of at least 32 bytes. |
| `rootcx-pool-users` | An empty `users` key. The CLI populates SQL identities and reloads PgBouncer. |
| `postgres-tls` | Base profile only. Server certificate with SAN `postgres.<namespace>.svc`. CloudNativePG manages its own certificate and `pg-ca`. |
| `gateway` | Server certificate with SAN `gateway.rootcx.internal`. |
| `ingress-client` | `ca.crt` and `client.p12`. Package the client certificate and key with an empty PKCS#12 password. Use SAN `core-ingress.workload.invalid`. |
| `rx-<app>-tls` | Create before deploying each app. Use both client and server purposes, CN `pool_<appId>` with the original ID, and SAN `pool-<app>.workload.invalid`. |

Prepare the following files in a private directory outside the repository. Write secret values without trailing newlines. Choose `base` or `replicated` and keep the same shell for the rest of the install.

```bash
profile=replicated
(
  set -eu
  umask 077
  cd /secure/tenant-a
  if [[ "$profile" == replicated ]]; then
    "${k[@]}" create secret generic database --type=kubernetes.io/basic-auth \
      --from-literal=username=rootcx --from-file=password=pg-password
  else
    "${k[@]}" create secret generic database --from-file=password=pg-password
    "${k[@]}" create secret generic postgres-tls --from-file=ca.crt \
      --from-file=tls.crt=postgres-tls.crt --from-file=tls.key=postgres-tls.key
  fi
  "${k[@]}" create secret generic core-keys --from-file=master --from-file=jwt
  "${k[@]}" create secret generic rootcx-pool-users --from-literal=users=
  "${k[@]}" create secret generic gateway --from-file=ca.crt \
    --from-file=tls.crt=gateway.crt --from-file=tls.key=gateway.key
  openssl pkcs12 -export -in ingress-client.crt -inkey ingress-client.key -passout pass: -out client.p12
  "${k[@]}" create secret generic ingress-client --from-file=ca.crt --from-file=client.p12
)
```

Protect the PKCS#12 file like a private key. Remove local credential copies according to your PKI policy.

### Configure Helm

Create `tenant.yaml` from the [tenant values](./chart/values.yaml). Replace both digests and choose a StorageClass. To enable app calls to Core, [prepare the second CA](#call-core-from-an-app) before installation.

```yaml
coreImage: registry.example.org/goverun/core@sha256:<core-digest>
connectorImage: registry.example.org/goverun/connector@sha256:<connector-digest>
storageClass: persistent
coreStorage: 4Gi
postgresStorage: 50Gi
```

For the **base profile**, continue to [start Core](#start-core).

For the **replicated profile**, add `cloudNativePG: true` and `replicatedCore: true` to `tenant.yaml`. Store business files in PostgreSQL. Mount the same trusted agent adapter on both replicas.

Create `database.yaml` from the [database values](./database/values.yaml). Use a PostgreSQL 16 image with pg_cron, pgmq and pgaudit, a version tag and a digest. Replace the example addresses with the exact Kubernetes API Service and endpoint IPs as `/32` or `/128` networks.

```yaml
image: registry.example.org/goverun/postgresql:16.13@sha256:<postgres-digest>
storage: 50Gi
storageClass: persistent
apiCidrs: ["192.0.2.1/32", "192.0.2.2/32"]
```

```bash
"${h[@]}" install goverun-db ./goverun-database-0.1.0.tgz -f database.yaml
"${k[@]}" wait --for=condition=Ready cluster.postgresql.cnpg.io/pg --timeout=10m
```

The database waits for at least one synchronous replica to confirm each write. Writes can stall when the cluster loses quorum.

### Start Core

```bash
"${h[@]}" install rootcx ./rootcx-tenant-0.2.0.tgz -f tenant.yaml --wait --timeout 5m
"${k[@]}" rollout status deployment/core
```

Configure your identity provider before opening traffic. For OIDC, create a `rootcx-identity` Secret with `ROOTCX_OIDC_ISSUER`, `ROOTCX_OIDC_CLIENT_ID`, `ROOTCX_OIDC_CLIENT_SECRET` and `ROOTCX_PUBLIC_URL`. Allow the provider’s HTTPS addresses in `coreHttpsCidrs`. Apply these variables only to Core and keep the configuration for future upgrades and restores.

```bash
"${k[@]}" set env --from=secret/rootcx-identity deployment/core --containers=core
"${k[@]}" rollout status deployment/core
"${k[@]}" port-forward --address 127.0.0.1 service/core 19100:9100
```

Stop the port forward after setup. Restrict the first sign-in to the designated administrator in your IdP. Configure subsequent roles in your IdP and Goverun.

### Route web traffic

Use a separate hostname for the control API on port `9100`. Restrict access to your HTTPS ingress controller with `ingressPeer.namespaceLabels` and `ingressPeer.podLabels`.

For browser apps, configure [`webIngress`](./chart/values.yaml) in the tenant values. Supply a tenant-specific DNS suffix, wildcard TLS Secret, ingress class and controller labels. Apply changes with `"${h[@]}" upgrade rootcx ./rootcx-tenant-0.2.0.tgz -f tenant.yaml --wait`. Preserve `Host`, `Origin`, streaming responses and WebSocket upgrades on the web entry point (port `9101`).

Authenticated clients call `POST /api/v1/apps/{app}/web-session`. Open the single-use link within 90 seconds to set an installation-specific cookie. Sessions expire with the original token. Periodic access checks can close open streams after revocation.

Core sends `X-Goverun-User`, `X-Goverun-Email`, `X-Goverun-Trace` and `X-Goverun-Ticket` over the workload’s mTLS connection. Use the [Next.js transaction helper](../../next/app/database.ts) to bind the ticket.

## Deploy an app

Package the app as an OCI image. Its HTTP server must accept connections on `127.0.0.1:8080` inside the pod. Use `DATABASE_URL` or `JDBC_URL` for the local connector. Only the connector holds SQL credentials. By default, NetworkPolicies limit app egress to the tenant SQL gateway.

For the checklist, prepare a [manifest](../../next/manifest.json) and build the Next.js image from the repository root.

```bash
cp -R next tasks
sed 's/__APP_ID__/tasks/g' next/manifest.json > tasks/manifest.json
docker build -t "$registry/tasks:$tag" tasks
docker push "$registry/tasks:$tag"
```

Save the image digest and allowed columns in `tasks/workload.json`. This example matches the [Kubernetes test](./tests/enterprise/tasks.py).

```json
{
  "image": "registry.example.org/goverun/tasks@sha256:<digest>",
  "collections": [{
    "entity": "tasks",
    "select": ["id", "owner_id", "title", "done"],
    "insert": ["owner_id", "title", "done"],
    "update": ["done"]
  }]
}
```

Each table needs a direct owner field. Omitting `insert`, `update` or `delete` disables that operation. Keep sensitive columns out of the projection. For a business action, declare it in the manifest and register a callback in `workload.json`. A delegated native callback can target one field on one record.

Create `rx-tasks-tls` and save a short-lived install token in a private file. The CLI needs operator access to the namespace. Core applies schema changes and rejects migrations that would discard existing values. Review those separately.

```bash
"${op[@]}" deploy ./tasks --chart ./rootcx-workload-0.2.0.tgz --token-file /secure/bearer
```

Assign users the `app:tasks:invoke` permission and the appropriate `app:tasks:tasks.read.own`, `app:tasks:tasks.create.own` and `app:tasks:tasks.update.own` permissions. Installing an app grants no automatic data administration rights.

Run `deploy` again to reconcile a deployment. An interruption can leave the route closed. Check for a running operation before clearing a stale `rootcx-onprem-operation` ConfigMap. It serializes deployments and backups. To close access and remove the workload while retaining its data, run `"${op[@]}" revoke tasks`.

### Bind an ORM transaction

Browser apps use `X-Goverun-Ticket`. For the native JSON API, call `/api/v1/native/pooled/<appId>/<path>` with the user’s identity. Core passes the ticket to the app in `X-RootCX-Ticket`. Begin a `READ COMMITTED` transaction and bind the ticket before the first query. Use the same transaction for every ORM call.

```python
with Session(engine) as db, db.begin():
    ticket = request.headers["X-RootCX-Ticket"]
    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    tasks = db.scalars(select(Task)).all()
```

A ticket covers one committed transaction within its validity window. Without a binding, the transaction cannot access governed rows. Native JSON requests and responses each have a 64 KiB limit. Use Core’s storage API for files.

## Call Core from an app

Enable `directApi: true` in the tenant values. Create a second CA per tenant for this API. Keep its keys separate from the SQL connector. Both Secrets use `ca.crt`, `tls.crt` and `tls.key` in PEM format.

| Secret | Certificate |
| --- | --- |
| `core-direct` | Server SAN `api.direct.rootcx.internal` |
| `rx-<app>-direct` | Client with one DNS SAN `<app>.direct.rootcx.internal`. The Java demo uses an EC P-256 key in PKCS#8 format. |

Keep policy files under operator control, outside app packages. For example, grant `expenses` access to its description and the caller’s file only on `POST /api/v1/native/pooled/expenses/services`.

```json
{
  "POST services": {
    "permissions": ["tool:describe_app", "app:expenses:files:read:own"],
    "tools": ["describe_app"],
    "files": true
  }
}
```

```bash
"${op[@]}" deploy ./expenses --chart ./rootcx-workload-0.2.0.tgz \
  --token-file /secure/bearer --direct-policy /secure/expenses.json
```

Routes match the uppercase method and relative path exactly. Omit the leading slash. A new policy revision invalidates existing delegations. Redeploy without `--direct-policy` to remove direct access while keeping SQL access.

Finish the ORM transaction before calling `ROOTCX_DIRECT_URL`. Use the mTLS key and certificate in `/direct` and verify the server with `/direct/ca.crt`. Pass the incoming `X-RootCX-Delegation` value as `Authorization: Bearer <delegation>` on each request. Reuse the HTTPS connection. Keep credentials out of shared client defaults, browsers, logs and model inputs.

| Endpoint on `https://api.direct.rootcx.internal:9443` | Scope |
| --- | --- |
| `POST /v1/tools/describe_app` or `POST /v1/tools/list_actions` | Listed tool and explicit permission. The calling app is the only target. |
| `GET /v1/files/<uuid>` | `files: true`, a matching `fileId` in the original request and read permission. Files belong to the calling app. Maximum 8 MiB. |
| `POST /v1/agents/<id>` with `{"message":"…"}` | Listed agent, `app:<id>:invoke` and delegated read tools. One short invocation without interactive approval. |
| `POST /v1/workflows/<uuid>` | Listed, active manual workflow. The creator or an administrator supplies `workflowId` and `requestId` UUIDs in the original request. Returns HTTP 202 and `executionId`. |

Core checks the app certificate, installation, route policy and caller permissions at issuance and use. Route sensitive writes through Core’s confirmation flow. Delegation ends when the parent request ends, the identity expires or seven seconds pass, whichever comes first.

The replicated profile stores usage in PostgreSQL and binds each delegation to the issuing Core’s database session. Losing that session blocks further use. The base profile uses an in-memory registry that resets on restart. Limits are eight calls per request, 32 concurrent calls per app and 96 per Core, including up to four concurrent file reads and eight agent invocations. Treat denials and timeouts as failures.

### Agents and background work

Core keeps the delegating user, agent chain and permission ceiling across tool calls. It checks current permissions at the native callback. Use narrowly scoped owners for jobs, crons and webhooks. Each trigger inherits its owner’s access.

Workflow submission stores the graph and permission ceiling when queuing work in pgmq. Core checks access at each step and on resume. Delegated workflows support control flow and authorized read tools. If a response is lost, reuse `requestId` for the same user, installation and workflow. Deduplication lasts as long as the execution record.

Use `assistantConfigMap` with `agent.json` and `index.ts` to mount a trusted adapter. Run an external harness under its own NetworkPolicy. Treat adapters loaded in Core and registered stdio MCP services as trusted infrastructure. Live MCP sessions stay on their original process.

### Size connection pools

Start with one pod per app. Use `--replicas 2` for a stateless app that needs redundancy. Each replica has a separate connector and pool.

- Two gateways at 50 connections, two Core pools at 20 and two election sessions reserve 142 of 180 PostgreSQL connections. That leaves 38 for the operator and internal work.
- To tolerate a gateway outage, keep app pools within 50 total connections and 12 per app role. Two pods can use six each. PgBouncer queues additional work.
- Each Core admits up to 256 native JSON calls and forwards 64 at once. A full queue or a wait over eight seconds returns HTTP 503 with `application ingress busy`. The web entry point uses a separate path.

One scheduler acquires messages. Jobs can run again after a failure. Use idempotency keys and check for a committed write before retrying. Measure queue times and throughput under your own workload.

## Back up and restore

Use OpenSSL 3 with CMS AES-GCM. Keep the decryption key outside the cluster. Save the SHA-256 receipt, immutable images, exact Helm packages, operator configuration and infrastructure certificates separately. Back up ingress configuration and external services with the platform.

```bash
ops=(python3 deploy/onprem/recovery.py --kubeconfig "$conf" --context "$ctx" --namespace "$ns")
"${ops[@]}" backup /vault/snapshot-001 --certificate backup-public.pem
"${ops[@]}" audit --output /vault/audit-001.cms --certificate backup-public.pem
"${ops[@]}" metrics --textfile /var/lib/node_exporter/textfile_collector/goverun-tenant-a.prom
```

In the **base profile**, backup stops Core and PostgreSQL, archives both volumes read-only and restarts the tenant. The archive includes SQL identities, app keys and workload release values. Allow downtime and enough private, encrypted temporary space for the uncompressed archives. Restore authenticates the CMS envelopes before writing the volumes.

In the **replicated profile**, backup takes an encrypted logical snapshot online. Format 3 retains revoked SQL roles with login disabled. A mismatch between active roles and deployments stops the backup. Keep an independent off-site copy.

### Restore to a new namespace

1. Keep ingress closed. Prepare a new namespace with the original Core and database images. Supply the required Secrets, new mTLS certificates and any direct API Secrets. The base restore starts Core automatically and restores database and Core secrets from the backup. Fence the original site before a base restore. For replicated recovery, generate fresh JWT and PostgreSQL credentials.
2. For the replicated profile, install the database chart with `recovery: true`. Install the tenant chart with `maintenance: true` and the matching profile. Start with empty volumes.
3. Set `destination` to the recovery namespace. For the replicated profile, set `MANIFEST_SHA256` from the trusted backup receipt. Use the original release packages.

```bash
destination=tenant-a-restore
args=()
if [[ "$profile" == replicated ]]; then
  args+=(--manifest-sha256 "${MANIFEST_SHA256:?Set the digest from the backup receipt}")
fi
python3 deploy/onprem/recovery.py --kubeconfig "$conf" --context "$ctx" --namespace "$destination" \
  restore /vault/snapshot-001 --certificate backup-public.pem --key backup-private.pem \
  --tenant-chart ./rootcx-tenant-0.2.0.tgz --workload-chart ./rootcx-workload-0.2.0.tgz "${args[@]}"
```

Recovery rebinds routes and invalidates temporary SQL tickets. The replicated restore keeps the vault master key, rotates app passwords and excludes sessions, nonces and temporary tickets. Reconcile revocations since the snapshot. Check the queue, roles, providers, files and external workloads.

Replicated recovery leaves Core in maintenance mode and disables cron jobs. Fence the original site before restarting either. Target only the recovery namespace. Run the first command to start Core. Review scheduled work before running the second command.

```bash
restore_helm=(helm --kubeconfig "$conf" --kube-context "$ctx" -n "$destination")
"${restore_helm[@]}" upgrade rootcx ./rootcx-tenant-0.2.0.tgz --reuse-values --set maintenance=false --wait
"${restore_helm[@]}" upgrade goverun-db ./goverun-database-0.1.0.tgz --reuse-values --set recovery=false --wait
```

Verify a read and a write as a limited user before reopening traffic.

### Upgrade and rotate credentials

Take a backup and retain the current charts and images before `helm upgrade`. Freeze writes or plan to replay changes after the snapshot. If the previous Core cannot read a migrated schema, restore the pre-upgrade snapshot with its original binaries in a fresh namespace. Verify recovery before switching traffic.

For the base profile, replace leaf certificates under the same CA in the existing Secrets. Restart PostgreSQL, Core and the apps in a controlled sequence. Verify a limited read and write. Changing the root CA requires a separate transition plan.

## Audit and monitoring

`rootcx_system.audit_log` records committed changes with the actor and, when available, the delegator. `pooled.http_audit` records route templates, methods, timestamps, HTTP status and the authenticated user when available. It excludes raw URLs, tokens and request bodies. These logs do not enumerate every row an app reads.

Join native requests to changes by trace ID. For direct calls, `parent_trace` links back to the original request. Use `source_app`, `installation`, `target` and `execution` to identify the caller and workflow. A stream’s HTTP status describes its opening response. Recovery closes unfinished traces with status 499. Check the mutation log before replaying a write.

Export both logs as encrypted JSONL to storage with independent retention controls. Run the metrics command every minute for the Prometheus textfile collector and load [the alert rules](./alerts.yaml). They monitor replica counts, freshness, SQL connections, synchronous replicas and traces open for two minutes to one hour. Long-lived streams can trigger this alert.

For a local check of the deployment rules and CLI, run the following from the repository root.

```bash
python3 -B deploy/onprem/tests/direct_contract.py
python3 -B deploy/onprem/tests/replica_contract.py
cargo test --locked -p rootcx-cli --bin rootcx
```
