# Deploy Goverun on Kubernetes

Run one tenant per namespace. Each app has its own Kubernetes Deployment. Users share the app’s pods and connection pools. Add replicas for availability as needed.

[Install a tenant](#install-a-tenant) · [Deploy an app](#deploy-an-app) · [Helm charts](#helm-charts) · [Operations](#operations) · [Test on kind](#test-on-kind)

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

Both profiles use PgBouncer, pg_cron and pgmq.

## Install a tenant

The platform team runs these commands once per tenant. The CLI creates the namespace and credentials, then installs the [official Helm chart](#helm-charts).

Use a cluster with an ingress controller, a network plugin that [enforces NetworkPolicies](https://kubernetes.io/docs/concepts/services-networking/network-policies/), and a default storage class for ReadWriteOnce volumes. The base profile uses one Core pod and one PostgreSQL instance. For [replicated PostgreSQL](#replicate-core-and-postgresql), choose that profile before the first step.

### Prepare the namespace

Install Node.js 22+, Helm, kubectl, Python 3.11+ and OpenSSL 3. Run the following in one Bash session. Set the kubeconfig and context explicitly. Replace `tenant-a` and the first app ID, `portal`, with your own names.

```bash
npm install -g goverun@0.3.0
conf="$HOME/.kube/config"
ctx=onprem
ns=tenant-a
pki="$HOME/.goverun/pki/$ns"
tenant=(--kubeconfig "$conf" --context "$ctx" --namespace "$ns")
k=(kubectl "${tenant[@]}")
bootstrap=(goverun operator bootstrap "${tenant[@]}" --pki "$pki" --app portal)

"${bootstrap[@]}"
```

Bootstrap enforces restricted Pod Security on the new namespace and creates database credentials and certificates. Back up `$pki` privately outside the cluster. Keep a separate directory per tenant. Repeat `--app` for additional apps.

### Use native accounts

For a fresh tenant, generate a one-time installation key. Only its SHA-256 digest goes to Kubernetes. If you already use [OpenID Connect](#connect-your-identity-provider), skip this step and configure your provider instead.

```bash
key=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=\n')
printf %s "$key" | openssl dgst -sha256 -r | cut -d ' ' -f1 | tr -d '\n' |
  "${k[@]}" create secret generic goverun-enrollment --from-file=sha256=/dev/stdin
```

Copy the original key into your password manager for the first sign-in. In a private terminal, use `printf '%s\n' "$key"` to view it. Keep the Kubernetes Secret for restarts.

### Configure HTTPS

Point both DNS names at your ingress controller. Supply the TLS Secrets in the tenant namespace, for example through your certificate manager.

| Host | TLS Secret | Route |
| --- | --- | --- |
| `core.example.com` | `core-tls` | CLI, sign-in and API on `core:9100` |
| `*.apps.example.com` | `wildcard-apps` | Apps on `core:9101` |

This example uses Traefik with TLS enabled on its HTTPS entry point. Replace the hosts, ingress class, namespace and pod labels to match your controller. Preserve the request host, origin, streaming responses and WebSocket upgrades. Keep the Core origin stable because passkeys depend on it.

Create the Core route once. The chart creates the wildcard app route.

```bash
"${k[@]}" create ingress goverun-core --class=traefik \
  --rule="core.example.com/*=core:9100,tls=core-tls"
```

Save the following as `tenant.yaml`. Use the exact HTTPS origin without a trailing slash. Check [all chart values](./chart/values.yaml) for storage, networking and optional services.

```yaml
delivery: true
nativeAuthSecret: goverun-enrollment
nativeAuthOrigin: https://core.example.com
ingressPeer:
  namespaceLabels: {kubernetes.io/metadata.name: ingress-system}
  podLabels: {app.kubernetes.io/name: traefik}
webIngress:
  domain: apps.example.com
  className: traefik
  tlsSecret: wildcard-apps
  namespaceLabels: {kubernetes.io/metadata.name: ingress-system}
  podLabels: {app.kubernetes.io/name: traefik}
```

### Install and verify

```bash
"${bootstrap[@]}" --install --values tenant.yaml
"${k[@]}" get pods,ingress,pvc
curl -fsS https://core.example.com/ready
```

Wait for the Core and PostgreSQL pods to be ready and both volumes to be bound. The endpoint should return `"ready":true`. For native accounts, run setup once. Enter the installation key at the hidden prompt and create a passkey in your browser.

```bash
export GOVERUN_SERVER=https://core.example.com
goverun setup --server "$GOVERUN_SERVER"
unset key
goverun whoami
goverun ps
```

An empty app list is expected. Register a backup passkey with `goverun passkey add` and [invite your team](../../cli/README.md#manage-employees). With OIDC, use `goverun login` in place of `goverun setup`.

### Approve an image

For a first deployment, use an HTTP app that listens on `0.0.0.0:8080`. For an app with PostgreSQL tables, follow [Review an ORM deployment](#review-an-orm-deployment) instead.

Set `IMAGE` to a reference your cluster can pull, such as `registry.example.com/portal@sha256:` followed by the full 64-digit digest. Work in a private directory. The folder name `portal` must match the app ID from bootstrap.

```bash
mkdir -p portal
printf '{"image":"%s"}\n' "${IMAGE:?Set IMAGE to the approved digest reference}" > portal/workload.json
op=(goverun operator "${tenant[@]}")
token=$(goverun login --server "$GOVERUN_SERVER")
"${op[@]}" deploy ./portal --token-file "$token"
goverun ps
goverun login portal
```

Open the private link within 90 seconds, then run `goverun audit portal`. To [manage access](#grant-access) for an existing account, use `goverun access portal viewer paul@example.com` to grant access and `goverun access portal none paul@example.com` to revoke it.

## Deploy an app

Developers can request a rollout without Kubernetes credentials. This flow requires `delivery: true`. The platform operator approves the image in `portal/workload.json` and runs the following command in the [operator terminal](#approve-an-image).

```bash
"${op[@]}" sync ./portal --token-file "$token" --watch
```

The operator checks for matching requests every 10 seconds. Renew the operator session before it expires. To process a pending request once, omit `--watch`.

In a separate terminal, sign in as an administrator on the same server. [Assign a role](../../cli/README.md#manage-employees) that allows an existing employee to deploy only `portal`.

```sh
export GOVERUN_SERVER=https://core.example.com
goverun login
goverun roles create portal-deployers admin:workloads.deploy:portal
goverun roles assign portal-deployers developer@example.com
```

The developer sets `IMAGE` to the approved reference and runs these commands from the HTTP app’s directory.

```sh
export GOVERUN_SERVER=https://core.example.com
goverun login
goverun deploy --server "$GOVERUN_SERVER" --app portal --image "$IMAGE" --wait
```

The CLI sends the digest and a request ID. Core queues the request for up to 15 minutes or until the developer’s session expires. The operator checks permissions and the approved digest before rollout. App access is a separate grant.

To resume a status check, run `goverun status ID --server "$GOVERUN_SERVER" --app portal`. Use `--request-id UUID` to retry the same request. For CI, supply a short-lived access token through `GOVERUN_TOKEN` or `--token-file`.

## Helm charts

The CLI bundles all three charts and pins the Core and connector images by digest. Each release also ships [Helm archives](https://github.com/RootCX/goverun/releases) and [OCI charts](https://helm.sh/docs/topics/registries/) in GHCR.

| Chart | Installed by | Purpose |
| --- | --- | --- |
| [`goverun`](./chart/values.yaml) | `bootstrap --install` | Core, network policies and the base PostgreSQL instance |
| [`goverun-workload`](./workload/values.yaml) | `operator deploy` or `sync` | One approved app and its connector |
| [`goverun-database`](./database/values.yaml) | `bootstrap --install --database-values` | 3 PostgreSQL instances managed by CloudNativePG |

To inspect the charts before installing, download the versions that match your CLI.

```sh
for chart in goverun goverun-workload goverun-database; do
  helm pull "oci://ghcr.io/rootcx/charts/$chart" --version "$(goverun --version)"
done
```

If you manage releases directly with Helm, [prepare the namespace](#prepare-the-namespace), credentials and HTTPS routes first. For the base profile, replace the `bootstrap --install` command with the following.

```bash
helm upgrade --install goverun oci://ghcr.io/rootcx/charts/goverun \
  --version "$(goverun --version)" --kubeconfig "$conf" --kube-context "$ctx" \
  --namespace "$ns" --values tenant.yaml --wait --timeout 10m
```

For upgrades, [back up the tenant first](#upgrade-and-rotate-credentials). Use the operator to install the workload chart. It verifies the rollout and registers the app with Core. A Helm release alone does not grant access.

## Connect your identity provider

For a fresh tenant, register `https://core.example.com/api/v1/auth/oidc/callback` with your OIDC provider. Save these settings in a private file outside your repository.

```dotenv
ROOTCX_OIDC_ISSUER=https://id.example.com
ROOTCX_OIDC_CLIENT_ID=goverun
ROOTCX_OIDC_BOOTSTRAP_SUB=replace-with-the-administrator-subject
ROOTCX_OIDC_CLIENT_SECRET=replace-with-your-client-secret
ROOTCX_PUBLIC_URL=https://core.example.com
```

```bash
"${k[@]}" create secret generic goverun-identity --from-env-file=/secure/tenant-a.env
```

In [`tenant.yaml`](#configure-https), replace `nativeAuthSecret` and `nativeAuthOrigin` with the following. Substitute the provider’s exact HTTPS destination addresses.

```yaml
identitySecret: goverun-identity
coreHttpsCidrs: ["192.0.2.1/32"]
```

Continue with [Configure HTTPS](#configure-https). Sign in as the designated administrator. Core checks both the issuer and the subject (`sub`) for this client. Managed OIDC tenants disable magic-link sign-in. Before an upgrade, reconcile duplicate issuer and subject pairs and provision identities for accounts that only have an email address.

## Review an ORM deployment

Use the same Goverun release for the CLI, operator and Core. The tenant must have delivery enabled, a certificate for `claims` and a separate operator identity. Start with a new app ID. Run your migrations on a development database, then [inspect the schema and set column access](../../cli/README.md#use-your-own-app).

**Developer.** With `admin:workloads.deploy:claims`, submit your image and selected tables. Set `GOVERUN_DEV_DATABASE_URL` in your local shell or CI secret store. Use the same image digest throughout.

```sh
goverun deploy ./claims --server https://core.example.com --app claims \
  --image "registry.example.com/claims@sha256:$DIGEST"
```

**Reviewer.** Sign in separately with `admin:workloads.approve:claims`. Check the old and proposed scopes, columns, references, import digest and image digest. Confirm which records are shared with the business owner. A catalog and a table of confidential orders can have the same SQL types. Goverun cannot infer which one should be private. Reject unclassified data or a policy you cannot justify. Use the deployment ID printed by the developer’s command. Copy the full plan hash from your review. Use `reject` instead of `approve` to decline.

```sh
goverun review "$ID" --server https://core.example.com --app claims
goverun approve "$ID" --plan "$PLAN" --server https://core.example.com --app claims
```

**Platform operator.** Bootstrap the tenant with `--app claims`. Keep the approved image in a private operator directory. Use the `tenant` flags from [Install a tenant](#install-a-tenant). The operator uses its own administrator identity and cluster credentials.

```bash
mkdir -p claims
printf '{"image":"registry.example.com/claims@sha256:%s"}\n' "$DIGEST" > claims/workload.json
token=$(goverun login --server https://core.example.com)
goverun operator "${tenant[@]}" sync ./claims --token-file "$token" --watch
```

Core checks the digest, parent revision and current permissions. Approval expires at the earliest of 15 minutes after submission and the participating access tokens’ expiration times. Signing out invalidates refresh sessions. To stop a pending deployment, revoke the relevant deployment permission or disable the account. Core generates the supported schema changes in one transaction. The operator rotates the SQL password and checks the rollout, ready pods and service endpoints before enabling the revision. A failed rollout leaves access closed. Check the deployment status and the applied revision before submitting a fresh plan. Never replay a developer’s SQL on the tenant database.

Users need `app:claims:invoke` and row permissions such as `app:claims:expenses.read.own`. Deployment alone grants no row access. Keep `workload.json` image-only for imported apps. The separate manifest path supports custom callbacks and direct service policies. For a local developer sandbox, Compose skips independent review. Keep `GOVERUN_LOCAL_IMPORT` off in shared environments.

### Grant access

Sign in as an administrator and select the Core origin with `GOVERUN_SERVER`. Use `goverun access shop viewer "$EMAIL"` to grant access, `goverun access shop --user "$EMAIL"` to inspect it and `goverun access shop none "$EMAIL"` to revoke it. For custom roles, use the [CLI](../../cli/README.md#manage-employees) or the tenant API with an administrator token.

| Request | JSON body |
| --- | --- |
| `POST /api/v1/roles` | `{"name":"shop-reader","permissions":["app:shop:invoke","app:shop:orders.read.own","app:shop:products.read"]}` |
| `POST /api/v1/roles/assign` | `{"userId":"EMPLOYEE_UUID","role":"shop-reader"}` |
| `POST /api/v1/roles/revoke` | `{"userId":"EMPLOYEE_UUID","role":"shop-reader"}` |

Replace `EMPLOYEE_UUID` with the verified ID. Assign and revoke roles in separate requests. An employee can hold several roles. Check the remaining grants after a revocation.

### Create private profiles on first use

Choose this mode before the first deployment when employees should start with empty accounts. Update Core, CLI and the operator together. Declare [`provision`](../../skills/goverun/references/postgresql.md#automatic-private-profiles) on one read-only identity table in `governance.json`. The app supplies no SQL or user IDs. The reviewer must hold both `admin:workloads.approve:shop` and `admin:workloads.identities:shop` through activation. Check which directory attributes will be copied, which fields the app can read and that local credentials cannot be used.

For a profile table named `customers`, grant `app:shop:invoke` and `app:shop:customers.read.own`. On the first authorized request, Core creates a row with a new database ID and records the link before the app receives its ticket. A concurrent first visit reuses the same ID. The row, link and audit evidence commit together. This copies initial values once. It does not synchronize later directory edits or grant access to orders.

A conflicting unique email stops profile creation. Goverun never claims an existing record. Use `goverun access shop` to check profile status. Removing app access preserves the profile. To suspend a link, use `unlink-user` with the exact pair and approved plan. A suspended profile stays suspended across new sessions and deployments. An identity administrator can restore only that original pair with `link-user`.

The profile recipe is fixed for this app. Private imports into `mapped` tables require manual linking. Choose the next option if employees need their previous records.

### Link an existing customer

Keep the employee directory separate from the app. A shop can use integer customer IDs, a shared catalog and private orders. In `governance.json`, use `shared` for the catalog, `mapped` with `owner: "customer_id"` for orders and `parent` with `owner: "order_id"` for order lines. If the shop has a customer table, use `mapped` with `owner: "id"` to keep it read-only.

Grant Paul `app:shop:invoke`, `app:shop:products.read` and `app:shop:orders.read.own`. An identity administrator with `admin:workloads.identities:shop` verifies Paul’s Goverun UUID and customer number against a trusted directory. Use the current active plan hash. The administrator must be a different person from Paul and the developer.

```sh
goverun link-user --app shop --server https://core.example.com --plan "$PLAN" "$PAUL_UUID" 42
```

Each app has its own one-to-one mapping. After binding a request, the ORM can use `SELECT rootcx_system.orm_customer_id('shop')` to populate new orders. PostgreSQL rejects a different owner. Without the link, Paul can still read the authorized catalog but cannot read or create private orders. To remove the link, use `unlink-user` with the same arguments. Reassigning an existing customer number also transfers access to its historical rows. Verify the account history first.

### Protect a read or transfer

Use `protectedRead: true` on a read-only table if every record disclosure needs an audit entry. The app’s SQL role loses all access to the table. For a table keyed by the linked customer number, set `tables.statements` in the proposed policy as follows.

```json
{
  "scope": "mapped", "owner": "id", "protectedRead": true,
  "select": ["balance"], "insert": [], "update": [], "delete": false
}
```

An administrator registers named actions in a Kubernetes Secret outside the app. Each entry binds a single active plan to an explicit field list. For example, replace `PLAN_HASH` with the complete reviewed hash in `actions.json`.

```json
[
  {
    "app": "shop", "name": "statement", "plan": "PLAN_HASH",
    "table": "statements", "fields": ["balance"],
    "destination": {"type": "read"}
  },
  {
    "app": "shop", "name": "finance", "plan": "PLAN_HASH",
    "table": "statements", "fields": ["balance"],
    "destination": {"type": "https", "url": "https://finance.example.com/statements"}
  }
]
```

Create the Secret in the tenant namespace and set `actionsSecret: goverun-actions` and `delivery: true` on the tenant chart. Update the Secret for each reviewed revision. An unknown action, a changed plan or an omitted field grant closes the path. Only Core mounts the file. Restrict `coreHttpsCidrs` to approved networks and use a recipient with a trusted TLS certificate on port 443. Redirects, query strings and credentials in URLs are refused.

```sh
kubectl --kubeconfig "$conf" --context "$ctx" -n "$ns" create secret generic goverun-actions --from-file=actions.json
```

The employee needs app access, `app:shop:statements.read.own` and `app:shop:action:finance` for the second action. Sign in directly to Core. An application cookie, a database ticket and an agent delegation cannot authorize the call. For a read, use `statement` and grant `app:shop:action:statement` instead.

```sh
goverun login --server https://core.example.com
goverun action finance --server https://core.example.com --app shop --record 42 --request-id "$(uuidgen)"
```

Core applies PostgreSQL row policies and records the requested key, fields, actor, policy and content hashes before returning or sending a record. The result is limited to 64 KiB. Only the approved JSON fields go to the recipient. The CLI prints the Core trace ID on standard error. This is the outbound idempotency key. If the connection to Core failed before it returned a trace, search the audit pages for the original request ID in `details.request_id`. A repeat of the same request ID by the same person in the same installation is refused once authorized. A new ID requests a new operation.

A 2xx response means the recipient accepted the request. For a timeout or an authorization event without an outcome, check with the recipient before requesting another transfer. Core never retries automatically. A tenant auditor with `admin:audit.read` can follow the trace.

```sh
goverun audit --server https://core.example.com --app shop --trace "$TRACE"
```

### Transfer existing rows

New tables start empty. A compatible change preserves existing rows. An ORM migration can change development data without changing the catalog. Goverun never infers data changes from a schema comparison.

For a small, insert-only transfer, prepare one JSON file outside the source tree and image. Use at most 500 rows in one table and 1 MiB per approved release. For private rows use approved insert columns and canonical employee UUIDs or linked integer customer IDs. PostgreSQL generates new primary keys. For a read-only catalog or a mapped identity table owned by `id`, include the original key and explicitly selected fields. In version 2, required fields without defaults can also be marked `importOnly` on these read-only tables. Their values stay out of app grants and audit row images. Check the original file privately during review. Never copy production credentials into a trial. These rows require operator review because they supply shared reference data. Parent-scoped imports, cross-table ID remapping, updates, deletes, arbitrary SQL and bulk restores are outside this path.

```json
{"table":"expenses","rows":[{"employee_id":"b7d234d0-13ee-4bc6-bd5a-8d27451817d9","title":"Train to Brussels"}]}
```

1. The developer adds `--adoption /secure/expenses.json` to the remote deploy command. Only the table, count and SHA-256 digest are attached to the proposal.
2. The reviewer independently checks the file contents, owner mapping, expected count and digest (`shasum -a 256 /secure/expenses.json`) against the plan before approving. The platform operator activates the reviewed revision as above.
3. Before the approval expires, a separate human with `admin:workloads.import:claims` runs the following command. The importer must be distinct from the developer and reviewer.

```sh
goverun import "$ID" /secure/expenses.json --server https://core.example.com --app claims
```

The CLI verifies the active plan before transferring the file. Core checks the bytes again. Private inserts run through the restricted application executor under each owner's row policy. Owners must be active human users with app access and creation rights. A rejected row rolls back the batch. The audit records the importing actor, trace and assigned owner. The same file digest cannot be imported twice for an app. This prevents exact replays only. Use an owner-scoped business key to prevent semantic duplicates in a different file.

## Operations

### Company CLI

Use a CLI and Core built from the same version. Expose Core using [HTTPS](#configure-https) and configure native accounts or your identity provider. The CLI needs the HTTPS origin of Core, separate from the app domain.

```sh
export GOVERUN_SERVER=https://core.example.com
goverun login
goverun ps
goverun describe shop
goverun access shop --user lea@example.com
goverun audit shop --changes --since 24h
goverun logs shop -f
```

Assign only the permissions the role needs using the [tenant API](#grant-access). App users don’t receive console access through `app:shop:invoke`. Core checks the caller on every request.

| Command | Tenant permission | Single-app alternative |
| --- | --- | --- |
| `ps` | `admin:workloads.read` | Use `describe` for one app |
| `describe shop` | `admin:workloads.read` | `admin:workloads.read:shop` |
| `access shop` | `admin:workloads.access.read` | `admin:workloads.access.read:shop` |
| `audit shop` | `admin:audit.read` | Requires a tenant auditor |
| `logs shop` | `admin:workloads.logs` | `admin:workloads.logs:shop` |

`access` shows grants from assigned and inherited roles, including disabled accounts and customer links. App policies and the caller’s identity can further restrict each action. The list shows up to 1,000 accounts and flags truncation. Use `--user EMAIL` or `--user UUID` to find an individual account.

By default, the chart gives Core no Kubernetes credentials. `Registered` means that Core has an active workload registration. Row security, access and audit come from the tenant database. To add observed replica counts and application logs, set these values in `tenant.yaml` before installing or upgrading the chart.

```yaml
console:
  live: true
  logs: true
  apiServer:
    - {cidr: 10.96.0.1/32, port: 443}
    - {cidr: 192.0.2.10/32, port: 6443}
```

Replace the example IPs and ports with your Kubernetes API Service and the endpoints required by your network plugin. Inspect them with `kubectl -n default get svc kubernetes` and `kubectl -n default get endpointslices -l kubernetes.io/service-name=kubernetes` using your cluster context. Allow only individual IPv4 or IPv6 addresses. [NetworkPolicy handling of address translation](https://kubernetes.io/docs/concepts/services-networking/network-policies/) varies by cluster. Test connectivity after endpoint changes.

Core uses a [projected token](https://kubernetes.io/docs/concepts/storage/projected-volumes/) and a [namespace Role](https://kubernetes.io/docs/reference/access-authn-authz/rbac/) to list Deployments on demand. Only the Core container mounts the token. `Running` requires registration, a current Deployment observation and all desired replicas ready and updated. This checks replica status only. Use `ps -a` to include workloads scaled to zero. A Kubernetes API failure returns an error.

Keep `logs: false` unless operators need application output. Enabling logs gives Core permission to list Pods and ReplicaSets and read pod logs throughout the tenant namespace. Use a dedicated namespace. The CLI endpoint checks ownership and reads only the current rollout’s `app` container. Logs can contain sensitive data. The CLI requests up to 1,000 lines with a 256 KiB tail per pod. Follow polls every two seconds and can miss lines during bursts or restarts. Use `audit` for recorded decisions and committed writes.

### Inspect a tenant

Run the following command using the operator credentials from [Install a tenant](#install-a-tenant).

```bash
goverun operator "${tenant[@]}" inventory
```

Compare the apps and agents registered in Core with the pending changes, Deployments and running containers observed in the namespace. Compare approved image digests with the actual container image IDs and ready replica counts. Registration alone does not establish that a pod is running. This command queries Kubernetes and PostgreSQL on demand.

Use `goverun audit --server "$SERVER" --app shop` to see the first page of app events. Continue with `--after ID`. Tenant-wide role changes and full permission snapshots are available to auditors through `GET /api/v1/audit/evidence` without an app filter, or in the encrypted audit export. Keep these records private.

Core administers a dedicated database. Restrict changes to pods, images, Secrets, labels and policies to platform administrators. App pods receive no Kubernetes credentials. Review app code that handles user data. Shared memory, caches and external stores need their own controls.

### Replicate Core and PostgreSQL

Use 3 worker nodes and [CloudNativePG](https://cloudnative-pg.io/docs/1.29/installation_upgrade/). Choose this profile before the initial bootstrap. Create `database.yaml` first. Add `--database-values database.yaml` to the `bootstrap` array before running either bootstrap command. The installer deploys `goverun-db` first, waits for PostgreSQL, then enables two Core replicas. Store business files in PostgreSQL.

Use a PostgreSQL 16 image with pg_cron, pgmq and pgaudit. Replace the example addresses with the exact Kubernetes API Service and endpoint IPs as `/32` or `/128` networks. See [database values](./database/values.yaml).

```yaml
image: registry.example.org/postgresql:16.13@sha256:<postgres-digest>
storage: 50Gi
storageClass: persistent
apiCidrs: ["192.0.2.1/32", "192.0.2.2/32"]
```

Writes wait for at least one synchronous replica.

<details>
<summary>Grant access to PostgreSQL tables</summary>

Run `goverun create tasks`, build and push its Dockerfile, and save the image digest and allowed columns in `tasks/workload.json` next to the generated `manifest.json`. Include `--app tasks` in bootstrap to provision its certificates.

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

```bash
"${op[@]}" deploy ./tasks --token-file "$token"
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

A ticket allows one committed binding. PostgreSQL checks the request at bind time and on each statement against the statement’s snapshot. An authorized statement can finish after revocation. A normally deferred check also runs at commit, but a client can request an earlier check. Without a binding, the transaction cannot access governed rows. Native JSON requests and responses each have a 64 KiB limit. Use Core’s storage API for files.

</details>

<details>
<summary>Delegate access to files, tools, agents and workflows</summary>

Add `--direct` to bootstrap to issue the dedicated certificates and enable the direct API on install. Keep this option on subsequent upgrades and renewals.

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
"${op[@]}" deploy ./expenses \
  --token-file "$token" --direct-policy /secure/expenses.json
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

Core keeps the delegating user, agent chain and permission ceiling across tool calls. It checks current permissions at the native callback. Use narrowly scoped owners for jobs, crons and webhooks. An agent trigger requires its original live grant for that trigger and owner. Register older triggers without a grant again under a named owner. Rebooting Core never assigns them to an administrator.

Workflow submission stores the graph and permission ceiling when queuing work in pgmq. Core checks access at each step and on resume. Delegated workflows support control flow and authorized read tools. If a response is lost, reuse `requestId` for the same user, installation and workflow. Deduplication lasts as long as the execution record.

Use `assistantConfigMap` with `agent.json` and `index.ts` to mount a trusted adapter. Run an external harness under its own NetworkPolicy. Treat adapters loaded in Core and registered stdio MCP services as trusted infrastructure. Live MCP sessions stay on their original process.

</details>

<details>
<summary>Size connection pools and replicas</summary>

Start with one pod per app. Use `--replicas 2` for a stateless app that needs redundancy. Each replica has a separate connector and pool.

- The base chart requests 1 GiB of RAM for PostgreSQL and caps it at 2 GiB. The replicated chart requests 2 GiB per database pod and caps each at 4 GiB. Any replica can become primary. Size for peak concurrent queries, connection pools, maintenance and the audit workload. Verify memory headroom under your own load before rollout.
- Two gateways at 50 connections, two Core pools at 20 and two election sessions reserve 142 of 180 PostgreSQL connections. That leaves 38 for the operator and internal work.
- To tolerate a gateway outage, keep app pools within 50 total connections and 12 per app role. Two pods can use six each. PgBouncer queues additional work.
- Each Core admits up to 256 native JSON calls and forwards 64 at once. A full queue or a wait over eight seconds returns HTTP 503 with `application ingress busy`. The web entry point uses a separate path.

One scheduler acquires messages. Jobs can run again after a failure. Use idempotency keys and check for a committed write before retrying. Measure queue times and throughput under your own workload.

</details>

<details>
<summary>Back up, restore and upgrade a tenant</summary>

Set `profile=base` or `profile=replicated`. Use the same context and namespace variables as the installation commands.

Use OpenSSL 3 with CMS AES-GCM. Keep the decryption key outside the cluster. Save the SHA-256 receipt, immutable images, exact Helm packages, operator configuration and infrastructure certificates separately. Back up ingress configuration and external services with the platform.

```bash
ops=(goverun operator recover --kubeconfig "$conf" --context "$ctx" --namespace "$ns")
"${ops[@]}" backup /vault/snapshot-001 --certificate backup-public.pem
"${ops[@]}" audit --output /vault/audit-001.cms --certificate backup-public.pem
"${ops[@]}" metrics --textfile /var/lib/node_exporter/textfile_collector/goverun-tenant-a.prom
```

In the **base profile**, backup stops Core and PostgreSQL, archives both volumes read-only and restarts the tenant. The archive includes SQL identities, app keys and workload release values. Allow downtime and enough private, encrypted temporary space for the uncompressed archives. Restore authenticates the CMS envelopes before writing the volumes.

In the **replicated profile**, backup takes an encrypted logical snapshot online. Format 3 retains revoked SQL roles with login disabled. A mismatch between active roles and deployments stops the backup. Keep an independent off-site copy.

### Restore to a new namespace

Fence the source site and keep ingress closed. Use the original release packages, image digests and storage sizes. In `restore.yaml`, keep the same tenant settings, including `directApi` if you enabled it. Replace the DNS suffix and recreate any external Secrets.

For the base profile, prepare a new namespace and a fresh CA directory. Repeat `--app` for every restored app. Include `--direct` if your apps use delegation.

```bash
destination=tenant-a-restore
restore_helm=(helm --kubeconfig "$conf" --kube-context "$ctx" -n "$destination")
goverun operator bootstrap --kubeconfig "$conf" --context "$ctx" --namespace "$destination" \
  --pki /secure/tenant-a-restore --app portal --app tasks
"${restore_helm[@]}" install goverun ./goverun-${VERSION}.tgz -f restore.yaml --set maintenance=true
```

Leave `--wait` off this install. With `WaitForFirstConsumer`, the recovery pods bind the empty volumes. Waiting for the volumes before starting recovery can stall the install. Base recovery restores the database and Core secrets and starts Core. It also restores the JWT signing key. Existing bearer tokens may work until they expire. Keep ingress closed through the token lifetime or rotate the signing key before reopening access.

For replicated recovery, pass `--database-values database.yaml` to bootstrap to generate fresh database and JWT credentials. Before installing the tenant chart, install `goverun-db` with `recovery: true` and wait for PostgreSQL. Set `cloudNativePG: true` and `replicatedCore: true` in `restore.yaml`. Set `MANIFEST_SHA256` from the trusted backup receipt.

```bash
args=()
if [[ "$profile" == replicated ]]; then
  args+=(--manifest-sha256 "${MANIFEST_SHA256:?Set the digest from the backup receipt}")
fi
goverun operator recover --kubeconfig "$conf" --context "$ctx" --namespace "$destination" \
  restore /vault/snapshot-001 --certificate backup-public.pem --key backup-private.pem \
  --tenant-chart ./goverun-${VERSION}.tgz --workload-chart ./goverun-workload-${VERSION}.tgz "${args[@]}"
```

Recovery rebinds routes and invalidates temporary SQL tickets. The replicated restore keeps the vault master key, rotates app passwords and excludes sessions, nonces and temporary tickets. Reconcile revocations since the snapshot. Check the queue, roles, providers, files and external workloads.

Replicated recovery leaves Core in maintenance mode and disables cron jobs. Fence the original site before restarting either. Target only the recovery namespace. Run the first command to start Core. Review scheduled work before running the second command.

```bash
restore_helm=(helm --kubeconfig "$conf" --kube-context "$ctx" -n "$destination")
"${restore_helm[@]}" upgrade goverun ./goverun-${VERSION}.tgz --reuse-values --set maintenance=false --wait
"${restore_helm[@]}" upgrade goverun-db ./goverun-database-${VERSION}.tgz --reuse-values --set recovery=false --wait
```

Verify a read and a write as a limited user before reopening traffic.

### Upgrade and rotate credentials

Take a backup and retain the current charts and images before `helm upgrade`. Freeze writes or plan to replay changes after the snapshot. If the previous Core cannot read a migrated schema, restore the pre-upgrade snapshot with its original binaries in a fresh namespace. Verify recovery before switching traffic.

Re-run bootstrap with the same PKI directory and all `--app` IDs at least weekly. Omit `--install` for routine certificate checks. Leaf certificates last 90 days. From day 60 the command renews them and restarts affected deployments. Use `--rotate` for early renewal. Plan for a restart window. Changing the CA needs a separate transition plan.

</details>

<details>
<summary>Audit and monitor activity</summary>

`rootcx_system.audit_log` records committed changes with the actor and, when available, the delegator. `pooled.http_audit` records route templates, methods, timestamps, HTTP status and the authenticated user when available. It excludes raw URLs, tokens and request bodies. These logs do not enumerate every row an app reads.

Join native requests to changes by trace ID. For direct calls, `parent_trace` links back to the original request. Use `source_app`, `installation`, `target` and `execution` to identify the caller and workflow. A stream’s HTTP status describes its opening response. Recovery closes unfinished traces with status 499. Check the mutation log before replaying a write.

Export both logs as encrypted JSONL to storage with independent retention controls. Run the metrics command every minute for the Prometheus textfile collector and load [the alert rules](./alerts.yaml). They monitor replica counts, freshness, SQL connections, synchronous replicas and traces open for two minutes to one hour. Long-lived streams can trigger this alert.

</details>

## Test on kind

Run either suite from the repository root with a local Docker socket, kind, Helm, kubectl compatible with Kubernetes 1.36, Rust, Python 3.11+, Node.js, npm, curl, `psql` and OpenSSL 3. Use a fresh output path for each run.

```bash
out=$(mktemp -d)
# Two local tenants, ORM pools, delegated access and reviewed schema deployment
bash deploy/onprem/qualify-enterprise.sh "$out/orm" --orm
# Broader qualification, including recovery
bash deploy/onprem/qualify-local.sh "$out/base.json"
bash deploy/onprem/qualify-enterprise.sh "$out/replicated"
```

Each suite builds images, creates a disposable cluster, deploys two tenants and deletes the cluster. The focused `--orm` run checks pools, tenant isolation, delegation and SQLAlchemy schema changes. It skips recovery, failover and the extended soak test. The base suite saves its report and Helm packages. The replicated suite uses synthetic accounts, a local OIDC provider, Traefik, Chromium, a deterministic agent and three ORMs. It imports a real SQLAlchemy model, checks independent approval, runs 200 employees through one shared app pod and verifies the restored revision. It also tests a five-minute web load, 280 concurrent requests to one Core, loss of a Core pod, an app pod and the PostgreSQL primary, and a restore into a fresh namespace.

Verify the replicated report offline. Runs longer than ten minutes also renew sessions halfway through. For a 15-minute run, set `GOVERUN_SOAK_SECONDS=900` before running the suite and replace `300` with `900` below.

```bash
(cd "$out/replicated" && shasum -a 256 -c SHA256SUMS)
python3 -B deploy/onprem/tests/enterprise/verify_results.py "$out/replicated" 300
```

A single host can exercise failover paths. Test site loss and capacity on your own infrastructure.
