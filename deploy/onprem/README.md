# Deploy Goverun on Kubernetes and OpenShift

Run one tenant per namespace. Each app has its own Kubernetes Deployment. Users share the app’s pods and connection pools. Add replicas for availability as needed.

[Install a tenant](#install-a-tenant) · [OpenShift](#openshift) · [Separate build cluster](#separate-build-cluster) · [Deploy an app](#deploy-an-app) · [Connect an assistant](#connect-an-assistant) · [Helm values](./chart/values.yaml) · [Operations](#operations) · [Test on kind](#test-on-kind)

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

Install one Helm release per namespace. The `goverun` chart runs Core and PostgreSQL and configures HTTPS routing and network policies. The same chart can run the build controller and create a dedicated build namespace. The operator manages app releases separately, so a team can deploy an app without upgrading the server.

Install the [native Goverun CLI](../../cli/README.md#install-or-upgrade), Helm, kubectl and OpenSSL 3. You’ll also need an ingress controller. Your cluster needs a default storage class for ReadWriteOnce volumes and a network plugin that [enforces NetworkPolicies](https://kubernetes.io/docs/concepts/services-networking/network-policies/).

### Choose an isolation profile

Choose once per tenant. Both profiles use the same CLI, identity checks, PostgreSQL policies and audit trail. Each replica serves multiple users.

| `isolation.profile` | Source builds | App and agent pods |
| --- | --- | --- |
| `standard` (default) | Dedicated sandbox per build | Restricted containers on the cluster runtime |
| `hardened` | Dedicated sandbox per build | A sandbox per pod, shared by the app and its connector |

Use `hardened` when employees can run untrusted code. Set `isolation.runtimeClassName` to an installed sandbox [RuntimeClass](https://kubernetes.io/docs/concepts/containers/runtime-class/). Override `builds.runtimeClassName` if BuildKit needs a different runtime. The platform team must qualify the actual runtime on every eligible node. A class name alone proves nothing about its isolation.

Source builds and hardened apps require Kubernetes 1.30+ with [admission policies](https://kubernetes.io/docs/reference/access-authn-authz/validating-admission-policy/). The installer needs cluster permissions to create policies and bindings. The chart denies pods with a missing or different runtime in the build namespace and, in hardened mode, on Goverun app pods. Keep Kubernetes write access restricted to the platform team. Test admission and network isolation before granting deployment access.

Changing profiles does not replace existing pods. Drain traffic and redeploy affected apps, then check `kubectl get pods -n "$ns" -l component=application -o custom-columns=NAME:.metadata.name,RUNTIME:.spec.runtimeClassName` before reopening access.

### Supported configurations

| Tenant | Build location | Validated configuration |
| --- | --- | --- |
| Linux Kubernetes | Same cluster | K3s 1.34.13 with gVisor for builds and app pods |
| Red Hat OpenShift | Same cluster | OpenShift 4.22.26 on x86-64, OpenShift sandboxed containers 1.14.1, Kata 4.2.0 and rootless BuildKit 0.35.2 |
| Red Hat OpenShift | Separate Kubernetes cluster | OpenShift Local 4.22.1 with `restricted-v2` and the standard app profile. K3s 1.34.13 with gVisor for builds |

All three use the base PostgreSQL profile and the same CLI. The single-cluster OpenShift test covered a source build, independent approval, publication to the integrated registry, HTTPS access, revocation, audit and redeployment. The Kubernetes and split tests also covered row isolation. The [replicated profile](#replicate-core-and-postgresql) was tested separately on Kubernetes and OpenShift. On OpenShift 4.22.26 we stopped a worker VM running a PostgreSQL primary, one Core and one app replica. Service resumed on the other two workers before the VM restarted. All workers shared one physical host. These tests do not establish multi-host availability or Red Hat certification.

The default `components: all` runs the enabled services together. For a separate build cluster, install the same chart twice, once with `components: tenant` and once with `components: builder`. Use a dedicated namespace for each release. Keep its role and volume identity policy stable across upgrades.

### Guided installation

Run `goverun up` and choose **Kubernetes** or **OpenShift**. Select a trusted context and a dedicated namespace. For K3s, choose **Kubernetes** and check the same cluster requirements below. **Set up a new organization** installs the bundled chart with passkeys, one Core, one PostgreSQL instance and isolated Git builds. These defaults apply to the guide. Direct Helm installs require [explicit build settings](#enable-source-builds).

Before starting, prepare the following.

- **Cluster.** Use Kubernetes 1.30+ with an enforced NetworkPolicy implementation, persistent storage, HTTPS ingress and a `gvisor` RuntimeClass. On OpenShift, review the [cluster-wide Kata reservation](#build-on-the-same-openshift-cluster) and use the `kata` RuntimeClass. Verify isolation on your workers before approving the installation.
- **Ingress.** Point the Core hostname and wildcard app domain at your ingress controller. Create the TLS Secrets `core-tls` and `wildcard-apps` in the tenant namespace when prompted.
- **Registry.** Provide a private project such as `registry.example.com/team`. For an in-cluster registry, use `service.namespace.svc:port/project` so the guide can allow the exact Service and matching pods. Prepare separate `kubernetes.io/dockerconfigjson` Secrets named `build-push` and `build-pull`. Scope both to the project and give only the former write access.
- **Network.** Review the API, ingress and registry destinations. Build jobs run offline unless you list dedicated read-only mirrors as `host=IPv4`. Point dependencies at those mirrors. If you use private certificate authorities, supply separate public CA bundles for the mirrors and the controller. Configure registry trust on the cluster nodes. For separate registry authentication hosts or custom routing, choose **Use a Helm values file** and [configure the routes](#enable-source-builds).

The guide asks before creating credentials and before installing. It checks the build worker and Core over HTTPS. The first approved deployment verifies registry access. Keep the private keys in the directory shown by the CLI. To save your installation settings for upgrades, run `helm get values goverun --namespace NAMESPACE --kube-context CONTEXT -o yaml > tenant.yaml` using the same kubeconfig.

Create an administrator passkey and choose to prepare an app. The guide provisions its certificate and creates a role scoped to deploying that app. Invite the developer privately, verify their account after activation and grant the role. Opening the app requires [separate access](#grant-access). Follow [Approve the image](#approve-the-image) for every deployment.

### Prepare the namespace

Run these commands in one Bash session. Replace `onprem` with your Kubernetes context and `tenant-a` with a dedicated namespace. Choose [replication](#replicate-core-and-postgresql) or [OpenID Connect](#connect-your-identity-provider) before bootstrap if you need them.

```bash
goverun --version
conf="$HOME/.kube/config"
ctx=onprem
ns=tenant-a
pki="$HOME/.goverun/pki/$ns"
tenant=(--kubeconfig "$conf" --context "$ctx" --namespace "$ns")
k=(kubectl "${tenant[@]}")
op=(goverun operator "${tenant[@]}")
bootstrap=(goverun operator bootstrap "${tenant[@]}" --pki "$pki")

"${bootstrap[@]}" --enroll
```

Bootstrap creates the namespace with restricted Pod Security, the database credentials and the certificates. It saves the one-time setup key in `$pki/installation-key`. Kubernetes receives only its SHA-256 digest. Keep the private directory outside the cluster and back it up securely. Use a separate directory for each tenant.

### Configure HTTPS

Point both DNS names at your ingress controller. Provision these `kubernetes.io/tls` Secrets in the tenant namespace, for example through your certificate manager.

| Host | TLS Secret | Purpose |
| --- | --- | --- |
| `core.example.com` | `core-tls` | CLI, sign-in and API |
| `*.apps.example.com` | `wildcard-apps` | Internal apps |

Save the following as `tenant.yaml`. Replace the domains, ingress class and controller labels. This example uses Traefik with TLS enabled on its HTTPS entry point. Keep the Core origin stable for passkeys. Preserve the request host, origin, streaming responses and WebSocket upgrades.

```yaml
delivery: true
nativeAuthSecret: goverun-enrollment
nativeAuthOrigin: https://core.example.com
coreIngress:
  host: core.example.com
  className: traefik
  tlsSecret: core-tls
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

### OpenShift

Follow [namespace setup](#prepare-the-namespace) and [HTTPS configuration](#configure-https). Use these values in place of the Traefik example. Adjust the domain, controller labels and DNS destination for your installation.

```yaml
podIdentity: assigned
global:
  dns:
    namespace: openshift-dns
    podLabels: {dns.operator.openshift.io/daemonset-dns: default}
    port: 5353
delivery: true
nativeAuthSecret: goverun-enrollment
nativeAuthOrigin: https://core.example.com
coreIngress:
  host: core.example.com
  className: openshift-default
  tlsSecret: core-tls
ingressPeer:
  namespaceLabels: {kubernetes.io/metadata.name: openshift-ingress}
  podLabels: {ingresscontroller.operator.openshift.io/deployment-ingresscontroller: default}
webIngress:
  domain: apps.example.com
  perApp: true
  className: openshift-default
  tlsSecret: wildcard-apps
  namespaceLabels: {kubernetes.io/metadata.name: openshift-ingress}
  podLabels: {ingresscontroller.operator.openshift.io/deployment-ingresscontroller: default}
```

OpenShift assigns the UID and volume group to each pod. Images must run with an arbitrary non-root UID and a read-only root filesystem. Keep app files readable and use `/tmp` for temporary writes. The tenant workloads keep their existing security context constraints.

`perApp` creates an exact Ingress host at deployment, such as `portal.apps.example.com`. This works with [wildcard routes disabled](https://docs.redhat.com/en/documentation/openshift_container_platform/4.22/html/networking_operators/configuring-ingress). DNS and the TLS certificate must still cover the app hosts. Every host targets Core. Switching routing modes requires redeploying existing apps.

For multi-node clusters, use a dedicated [IngressController](https://docs.redhat.com/en/documentation/openshift_container_platform/4.22/html/networking_operators/configuring-ingress) with `NodePortService` if host-networked routers cannot reach Core across nodes. Select the tenant namespace, route both DNS names through that controller and use its class and pod labels in both ingress settings. For example, a controller named `goverun` uses `openshift-goverun` and the label value `goverun`. Check the actual names with `oc get ingressclass` and `oc -n openshift-ingress get pods --show-labels`.

### Build on the same OpenShift cluster

Use this profile when the platform team controls the cluster’s [Kata annotations](https://kata-containers.github.io/kata-containers/pod-annotations/#hypervisor-options). The chart reserves per-pod Kata configuration for **one Goverun build namespace per cluster**. Other namespaces can still use Kata with its defaults. If other teams need overrides or another tenant needs its own builder, use a [separate build cluster](#separate-build-cluster).

Follow [Enable source builds](#enable-source-builds) and merge these settings into `tenant.yaml`.

```yaml
isolation:
  profile: hardened
  runtimeClassName: kata
builds:
  enabled: true
  openShiftSandbox: true
  kataFileCapabilities: true
  requireSourceApproval: true
```

Each Job and each app replica gets its own Kata VM. The chart installs two cluster-wide admission policies when you enable `kataFileCapabilities`. Only the Goverun controller can submit Jobs in the build namespace. Only the Kubernetes Job controller can create their pods. Admission rejects other per-pod Kata overrides, writable build roots, disk-backed scratch volumes and ephemeral containers in build pods.

BuildKit needs the file capabilities of `newuidmap` and `newgidmap`. Its dedicated SCC allows UID 1000, `SETUID`, `SETGID` and unconfined seccomp inside the VM. The [VirtioFS filter](https://virtio-fs.gitlab.io/virtiofsd/doc/virtiofsd/passthrough/xattrmap/index.html) selects the `security.capability` prefix. The chart also drops `SETFCAP` from the host daemon and keeps build writes in memory. App containers drop all capabilities and use a read-only root. The build runs **before** source approval. Publication requires an independent source hash and the exact image digest.

Before installation, check existing Kata users and restrict write access to the build namespace, admission policies and bindings. Verify the runtime, effective daemon capabilities and memory limits on each eligible worker. A successful build alone cannot verify the host configuration. Test a representative build against the Job’s 2 GiB memory limit.

If your policy requires seccomp inside the guest, check the effective profile there. On our OpenShift 4.22.26 test cluster, Kata set `disable_guest_seccomp = true`. Application pods requested `RuntimeDefault`, but processes inside the VMs reported `Seccomp: 0`.

Before changing the setting in either direction, pause submissions, finish builds and pending publications, then stop the controller. Wait for all Jobs and pods in `<tenant>-builds` to disappear. A policy change can block cleanup of pods created under the previous policy.

```bash
"${k[@]}" get kataconfig
"${k[@]}" get runtimeclass kata -o custom-columns=NAME:.metadata.name,HANDLER:.handler
"${k[@]}" rollout status deployment/goverun-builder --timeout=5m
"${k[@]}" logs deployment/goverun-builder
```

At startup the controller runs a disposable build without registry access. It checks `RUN` as UID 1001 and verifies that the exported file retains UID and GID 1001. This checks one scheduled Job. Before rollout, repeat on every eligible worker, verify admission and network isolation, then use `goverun deploy` with a pinned base image. Check that publication requires approval and the app responds through Core. Keep the SCC and node security settings intact if a check fails.

For the integrated registry, give the controller push rights in a dedicated project and grant the app service account pull rights. Use `image-registry.openshift-image-registry.svc:5000/<project>` as `repositoryPrefix`. Include the registry service CA and Core CA in `controllerCA`. Rotate the push credential before it expires. Add the registry to the existing `builds.controllerEgress` list by namespace and pod labels so the rule survives a pod IP change. Verify the labels and include the Service address if required by your network plugin.

```yaml
- namespace: openshift-image-registry
  podLabels: {docker-registry: default}
  port: 5000
```

### Enable source builds

Add the following to `tenant.yaml` to let developers run `goverun deploy` with Git and a Dockerfile. The chart installs the controller and creates `<tenant>-builds`. You need permission to create that namespace. Keep it exclusive to Goverun. The tenant namespace keeps its restricted Pod Security settings.

1. Provision a private registry project for this tenant. In the **tenant** namespace, create two `kubernetes.io/dockerconfigjson` Secrets. Give `build-push` write access to this project only and `build-pull` read access only. Bootstrap creates the controller identity, `goverun-build-worker`. Rerun bootstrap when upgrading an existing installation.
2. Provide a sandbox RuntimeClass compatible with [rootless BuildKit](https://github.com/moby/buildkit/blob/master/docs/rootless.md#docker). Validate the runtime and admission policies on your cluster first. Use a VM-backed runtime where your policy requires hardware isolation. The disposable Job uses user namespaces, `SETUID`, `SETGID`, unconfined seccomp, unconfined AppArmor where configured, and `--oci-worker-no-process-sandbox`. Treat the **entire Job** as untrusted. Restrict who can create workloads in the build namespace and enforce the approved runtime there. Never enable `localImages` in production.
3. Replace every example address below. Allow the controller to reach the Kubernetes API, Core over HTTPS, and your registry and its authentication service. Check the Service and endpoint addresses your network plugin actually filters. If routing Core through an internal ingress Service, set `ingressIP` to its ClusterIP and `ingressPort` to its pod target port. Otherwise allow Core’s external HTTPS endpoint in `controllerEgress`.

```yaml
isolation:
  profile: hardened
  runtimeClassName: isolated
builds:
  enabled: true
  requireSourceApproval: true
  repositoryPrefix: registry.example.com/team
  pushSecret: build-push
  pullSecret: build-pull
  controllerEgress:
    - {cidr: 10.96.0.1/32, port: 443}      # API Service
    - {cidr: 192.0.2.11/32, port: 6443}    # API endpoint
    - {cidr: 192.0.2.12/32, port: 443}     # registry
    - {cidr: 192.0.2.13/32, port: 443}     # Core ingress
  https:
    - {host: mirror.example.com, ip: 192.0.2.10}
```

Jobs get no Kubernetes token, push credentials or Docker socket. Network policy allows only TCP 443 to the IPs in `https`. Each mirror has a static host entry. Use dedicated, read-only mirrors with no forwarding to arbitrary URLs. Point Dockerfiles and package managers at those mirrors and pin base images by digest. An IP rule cannot inspect HTTP content or distinguish hosts sharing an address. Keep the push registry and internal services off those IPs.

For private CAs, configure `builds.caBundle` for the builder and `builds.controllerCA` for the controller. Configure registry trust on cluster nodes separately. Use public certificates only in Helm values. Allow uploads up to 16 MiB at the Core ingress.

### Separate build cluster

Use this layout when the tenant cluster cannot run a sandboxed BuildKit Job. The controller polls Core over HTTPS. It has no Kubernetes access to the tenant cluster. Reserve one controller and one private registry project per tenant.

1. Add the following to `tenant.yaml`. Provision the read-only `build-pull` Secret here or use your cluster’s native image pull permissions. Omit `pullSecret` in the latter case.

```yaml
components: tenant
builds:
  enabled: true
  requireSourceApproval: true
  repositoryPrefix: registry.example.com/team
  pullSecret: build-pull
```

2. [Install and verify](#install-and-verify) the tenant. Prepare a dedicated namespace on the build cluster. Transfer only the controller token through your secret manager or the pipe below. The operator needs access to both contexts during setup. Keep shell tracing off.

```bash
buildctx=build-cluster
pool=tenant-a-builder
bk=(kubectl --kubeconfig "$conf" --context "$buildctx" -n "$pool")
"${bk[@]}" create namespace "$pool"
"${bk[@]}" label namespace "$pool" pod-security.kubernetes.io/enforce=restricted
"${k[@]}" get secret goverun-build-worker -o go-template='{{.data.token | base64decode}}' |
  "${bk[@]}" create secret generic goverun-build-worker --from-file=token=/dev/stdin
```

3. Create the scoped `build-push` Secret in the controller namespace. Save the following as `builder.yaml`. Replace the addresses with the build cluster’s API endpoints, registry, Core and read-only mirrors. The controller must resolve Core and the registry over trusted HTTPS. Use the same repository prefix on both sides.

```yaml
components: builder
coreIngress:
  host: core.example.com
builds:
  enabled: true
  repositoryPrefix: registry.example.com/team
  pushSecret: build-push
  runtimeClassName: isolated-builds
  controllerEgress:
    - {cidr: 10.96.0.1/32, port: 443}
    - {cidr: 192.0.2.11/32, port: 6443}
    - {cidr: 192.0.2.12/32, port: 443}
    - {cidr: 192.0.2.13/32, port: 443}
  https:
    - {host: mirror.example.com, ip: 192.0.2.10}
```

4. Install the same chart on the build cluster. This release creates the controller, its restricted permissions and the isolated Job namespace. No application or database runs in this release.

```bash
helm upgrade --install goverun oci://ghcr.io/rootcx/charts/goverun \
  --version "$(goverun --version)" --kubeconfig "$conf" --kube-context "$buildctx" \
  --namespace "$pool" --values builder.yaml --wait --timeout 10m
"${bk[@]}" rollout status deployment/goverun-builder
```

Continue with [app delivery](#deploy-an-app). For image approval, read the controller logs with `"${bk[@]}" logs deploy/goverun-builder`. Use the original tenant context for every `goverun operator` command.

### Install and verify

```bash
helm upgrade --install goverun oci://ghcr.io/rootcx/charts/goverun \
  --version "$(goverun --version)" --kubeconfig "$conf" --kube-context "$ctx" \
  --namespace "$ns" --values tenant.yaml --wait --timeout 10m

"${k[@]}" get pods,ingress,pvc
curl -fsS https://core.example.com/ready
```

Look for `"ready":true`. With the base profile, both volumes should be bound. For native accounts, enter the installation key at the hidden prompt and register a passkey.

```bash
export GOVERUN_SERVER=https://core.example.com
goverun setup --server "$GOVERUN_SERVER"
goverun whoami
goverun ps
```

An empty app list is expected. Keep the enrollment Secret for restarts. On upgrades from older clients, bootstrap may renew the Core ingress certificate once to replace legacy PKCS#12 encoding. Plan for a Core restart. Add a backup passkey with `goverun passkey add` and [invite your team](../../cli/README.md#manage-employees). With OIDC, replace `goverun setup` with `goverun login`.

[Chart values](./chart/values.yaml) · [Replicated PostgreSQL](#replicate-core-and-postgresql) · [Upgrades](#upgrade-and-rotate-credentials)

## Deploy an app

If your platform team has already configured delivery, [deploy from your checkout](#deploy-from-your-checkout).

With source builds enabled, a developer submits a commit. Goverun builds the image in a disposable Job. The platform operator approves the exact image before it runs. [Database changes](#review-an-orm-deployment) require a separate review.

### Prepare delivery

For an HTTP app called `portal`, have it listen on `0.0.0.0:8080`. From the operator terminal, provision its certificate once. Grant the developer permission to deploy this app. Opening the app requires [a separate grant](#grant-access).

```bash
"${bootstrap[@]}" --app portal
goverun roles create portal-deployers admin:workloads.deploy:portal
goverun roles assign portal-deployers developer@example.com
```

### Deploy from your checkout

Install the matching CLI and Git. Commit your changes, including the Dockerfile. From the app directory, run the same command each time.

```sh
goverun deploy
```

On the first run, choose **Your organization**, sign in or accept your invitation and confirm the app ID. Verify the destination before upload. To link explicitly, run `goverun login --server https://core.example.com` and `goverun link --server https://core.example.com --app portal`.

The CLI sends the committed files under this directory to Core, prints the build ID and waits for approval and rollout. You don’t need Docker, CI, registry access or Kubernetes credentials. Check the target with `goverun link`. Use `goverun deploy --local` for a local run or `goverun unlink` before switching targets.

Review what’s in Git first. The CLI rejects dirty checkouts, symlinks, submodules, common credential paths and private key markers. It cannot detect every secret. The builder applies `.dockerignore` **after** upload. Each context can contain up to 4,096 regular files and 16 MiB encoded. The output image archive must be smaller than 1 GiB.

Each tenant with source builds has one controller. It keeps up to three candidate images on temporary storage while they await approval. A controller restart discards unpublished candidates. Core admits up to 16 queued or running builds, one per app. It removes the temporary input when claimed or when an expired request is cleaned up. Queue data can be lost on database restart or failover. Build requests expire after 15 minutes or at session expiry, whichever comes first. If a Job fails, share its build ID with the operator. Run `goverun deploy` again for a new build.

### Approve the image

Match the developer’s build ID to the controller’s `staged` line. The image stays on the controller until a separate administrator approves that deployment ID and digest. An ORM deployment also requires a third person to review the plan.

The example enables `builds.requireSourceApproval`. Obtain a clean checkout of the reviewed commit from a trusted repository. Set `TRUSTED_APP_DIR` to the app directory in **that checkout**. The operator CLI hashes the same committed files, paths and executable bits as `goverun deploy`. Core compares that hash with the upload. A commit ID or hash supplied by the developer alone cannot prove origin. Without this option, independent source verification is optional. Pin dependencies separately. The source hash only covers the uploaded files and commit.

```bash
"${k[@]}" logs deploy/goverun-builder
```

Use the approved reference, including its `@sha256:…` digest. From a private directory outside the developer’s checkout, run the following using the variables from [Install a tenant](#install-a-tenant).

```bash
read -r -p "Deployment ID > " ID
read -r -p "Approved image reference > " IMAGE
SOURCE=$(goverun source-hash "${TRUSTED_APP_DIR:?Set the trusted app directory}")
mkdir -p portal
printf '{"image":"%s"}\n' "${IMAGE:?Expected an approved image reference}" > portal/workload.json
token=$(goverun login --server "$GOVERUN_SERVER")
"${op[@]}" sync ./portal --deployment "$ID" --source-sha256 "$SOURCE" --token-file "$token"
```

Each approval applies to one deployment, even if another request uses the same digest. Core checks live permissions before registry upload, on registry confirmation and in the transaction that opens the route. A revoked request cannot activate a new revision. If upload has already started, the registry may retain the image. Configure retention on your private registry. The developer sees `deployed` after the rollout and final authorization succeed.

### Automate deployments

Source builds reject externally supplied images by default. To use your own trusted pipeline, leave builds disabled or explicitly set `builds.allowExternalImages: true`. This allows deployments without Goverun build provenance. The operator must still approve an exact deployment ID and digest. Disable `builds.requireSourceApproval` for this mode and omit `--source-sha256` for external images.

To deploy from a checkout using CI, publish each image under the full Git commit SHA and use immutable tags. Add `--repository registry.example.com/team/portal` to `goverun link`. The CLI needs Docker Buildx and registry read access for this option. A pipeline that already knows the digest can submit it directly.

```sh
goverun deploy --server https://core.example.com --app portal --image "$IMAGE" --wait
```

Supply a short-lived access token through `GOVERUN_TOKEN` or `--token-file`. Pending deployments expire after 15 minutes or at session expiry, whichever comes first. Use `goverun status ID --server https://core.example.com --app portal` to resume a status check and `--request-id UUID` to retry the same request.

## Connect your identity provider

Omit `--enroll` during bootstrap. For a fresh tenant, register `https://core.example.com/api/v1/auth/oidc/callback` with your OIDC provider. Save these settings in a private file outside your repository.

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

## Connect an assistant

Use the managed MCP endpoint when employees need to work with their own records from an assistant. Each employee signs in to Core and approves a separate connection. The assistant gets access to the operations you publish for that connection. It never needs a database credential or a Core administrator token.

| What the employee needs | What to configure |
| --- | --- |
| Read their own records | Register the client and publish a read operation. |
| Create a record or submit a request for review | [Enable writes](#control-writes-and-approvals). Use [record selection](#bind-an-approval-to-one-record) to bind the request to a specific version. |
| Ask a company agent to perform a check | [Register a task](#run-a-delegated-task). To require the check for a submission, [bind it to the operation](#require-an-agent-check-before-approval). |

The first two paths work with an empty agent list. An MCP client can run on an employee’s device or in a provider’s cloud. Approve every provider that will receive results. A single shared service token cannot represent multiple employees.

### Supported MCP clients

Each client below can read an employee’s own record, renew access and submit a request for independent approval. Register each client separately and enable only the scopes it needs.

| Client | To submit a request |
| --- | --- |
| ChatGPT Pro (web) | Grant read and write access when connecting. |
| Claude Pro (web) | After granting write access, select the record again. |
| Claude Code 2.1.354 | Sign in again to consent to writes. |
| Codex CLI 0.179.0, Pi 1.10.0, Hermes Agent 1.0.8, OpenClaw 2026.12.17 | Request both scopes when connecting. |

Support covers the listed web plans and CLI versions. We tested the CLI clients on Linux ARM64 with a controlled model provider. Enterprise workspaces and desktop apps are outside this scope.

To end access, [revoke the connection in Goverun](../../cli/README.md#manage-connections-across-a-tenant). Signing out of a client can leave its server authorization active.

### Register the client

Use a private directory outside the repository. Create three JSON files and use a new Secret name for each policy revision. Start with one personal client and one read operation.

1. In `clients.json`, replace the example client ID and redirect URI with the exact values registered for the client. A public client must support authorization code with PKCE S256 and the MCP resource parameter. For a confidential client add `client_secret_sha256` with the lowercase SHA-256 hex digest of its high-entropy secret. Configure the secret itself only in the client.

```json
[{
  "client_id": "expenses_client",
  "name": "Expenses assistant",
  "grant_ttl_hours": 720,
  "idle_timeout_hours": 24,
  "redirect_uris": ["https://assistant.example.com/oauth/callback"],
  "scopes": ["mcp:read"],
  "policy": "pilot"
}]
```

2. In `operations.json`, select an installed app, an entity with a direct UUID owner and the fields allowed to leave Core. This example requires a governed `mcp_expenses.expense` entity. Adapt it to your app. A limit rejects the entire read if more rows match.

```json
[{
  "policy": "pilot",
  "operation": "expenses",
  "appId": "mcp_expenses",
  "entity": "expense",
  "fields": ["amount"],
  "maxRows": 100
}]
```

3. Save `[]` in `agents.json` until you have an approved execution endpoint. Create the Secret in the tenant namespace.

```sh
kubectl -n "$NAMESPACE" create secret generic assistant-policy-1 \
  --from-file=GOVERUN_MCP_CLIENTS=clients.json \
  --from-file=GOVERUN_MCP_OPERATIONS=operations.json \
  --from-file=GOVERUN_MCP_AGENTS=agents.json
```

4. Add `mcpSecret: assistant-policy-1` to the [tenant values](#configure-https) and run the [Helm upgrade](#install-and-verify). Use native accounts with an HTTPS `nativeAuthOrigin` or the [OIDC configuration](#connect-your-identity-provider). Keep the policy, signing keys and public origin identical across Core replicas. A change to any of the three JSON strings, including whitespace, invalidates existing authorizations. Wait for rollout to finish before reconnecting.

5. As an administrator, grant the connection, app and operation permissions to the pilot group. These example commands target one employee.

```sh
goverun roles create expense_assistant mcp:connect:pilot app:mcp_expenses:invoke \
  app:mcp_expenses:expense.read.own app:mcp_expenses:mcp:expenses.read
goverun roles assign expense_assistant "$EMAIL"
```

Add `https://core.example.com/mcp` as a remote Streamable HTTP server in the assistant. Choose the registered OAuth client and sign in. Call `list_operations` and then `list_own` with `{"operation":"expenses"}`. Core selects the owner from the authorization. Clients cannot supply a user, filter or SQL statement.

Managed mode replaces the workspace tools on `/mcp`. Leave `mcpSecret` unset to retain the existing workspace endpoint. Only pre-registered client IDs and redirects are accepted. For a public client that requires a [Client ID Metadata Document](https://datatracker.ietf.org/doc/html/draft-ietf-oauth-client-id-metadata-document-03#section-9.2), verify the document out of band. Pin its HTTPS URL as `client_id`, copy its `client_name` and `redirect_uris`, and set `"metadata_document": true`. Only verified public registrations enable this discovery flag. Omit the client secret for this flow. Core resolves only these local entries. There is no dynamic registration or fetching of client documents.

A public client ID identifies a configuration. It does not attest a particular device, process or person at the keyboard. Do not share a personal connection across users.

The chart's `coreIngress` routes every path under `/` to Core. For a cloud assistant, keep that ingress private and publish only these paths through an HTTPS reverse proxy on your infrastructure.

| Purpose | Public paths |
| --- | --- |
| Tool calls | `/mcp` |
| Discovery | `/.well-known/oauth-protected-resource`, `/.well-known/oauth-protected-resource/mcp`, `/.well-known/oauth-authorization-server` |
| Sign-in and consent | `/oauth/authorize`, `/oauth/login`, `/oauth/consent` |
| Token exchange and revocation | `/oauth/token`, `/oauth/revoke` |

Match paths exactly. Keep administrative APIs private. If you use OIDC, the employee’s browser also needs access to the sign-in flow and callback. Preserve the public origin and authorization header, verify TLS to the upstream and apply request limits. Exclude authorization headers, cookies, request bodies and query strings from logs.

### Set connection lifetimes

Set both limits per client in `clients.json`. Core shows them to the employee before consent.

| Setting | Default | Meaning |
| --- | --- | --- |
| `grant_ttl_hours` | 720 (30 days) | Maximum time from consent. Choose 1 to 720 whole hours. |
| `idle_timeout_hours` | 24 or the shorter grant lifetime | Maximum time between token renewals. Choose 1 to `grant_ttl_hours` whole hours. |

A native sign-in lasts 15 minutes. An assistant can keep working after that session expires. With managed OIDC the Core session also limits the connection. Access tokens last at most five minutes. Each successful renewal rotates the refresh token and moves the idle deadline up to the original limit. Background renewals count as activity. Once either limit expires, the employee must reconnect.

Core checks current permissions on every governed action. [Revoke a connection](../../cli/README.md#manage-connections-across-a-tenant) to stop access immediately. Signing out of all native sessions also ends the employee’s connections. Updating the client policy invalidates existing grants across the tenant. Upgrading Core alone never extends an existing grant.

### Control writes and approvals

Add `mcp:write` to the client's scopes and `createFields` to a permitted operation. Grant both the app’s `create.own` and the operation’s `create` permission. Request a new authorization with both scopes.

Discovery requests `mcp:read` by default. When an eligible client with a read grant attempts a permitted write, Core returns HTTP 403 with an [`insufficient_scope` challenge](https://modelcontextprotocol.io/specification/latest/basic/authorization). Reconnect with `mcp:read mcp:write`, approve the new scope and select the record again. The old reference belongs to the previous grant. Keep clients that cannot request both scopes read-only.

For a separate reimbursement request, use the following operation.

```json
{
  "policy": "pilot",
  "operation": "reimbursement",
  "appId": "mcp_expenses",
  "entity": "reimbursement",
  "fields": [],
  "createFields": ["amount"],
  "approvalRequired": true
}
```

```sh
goverun roles create expense_requester app:mcp_expenses:reimbursement.create.own \
  app:mcp_expenses:mcp:reimbursement.create
goverun roles assign expense_requester "$EMAIL"
goverun roles create expense_reviewer app:mcp_expenses:mcp:reimbursement.approve
goverun roles assign expense_reviewer "$REVIEWER"
```

The client calls `create_own` with `operation`, a fresh UUID `requestId` and `values` such as `{"amount":"42.00"}`. Use the same ID on retries. A pending result includes the request ID and `mandateId`. Your trusted review flow submits those IDs, the same operation and values, and `approve` as a boolean to `POST /api/v1/mcp/approvals` using the reviewer's own interactive Core session. The reviewer must be a different person. The request expires after 15 minutes or when the mandate expires, whichever comes first.

Approval creates one record. It does not execute a payment or approve a pre-existing row. The approval policy covers that MCP operation. Review other permissions separately, including direct application writes. Core stores a binding to the request, so your review flow must supply the original values.

For ORM access, start with a directly owned entity and explicit selectable or insertable columns. A v2 mapped table can opt into read-only access with `"mapped": true` if it has a separate owner column, a verified customer link and no protected read. Shared and parent-owned tables, implicit fields and mapped writes are outside this contract.

### Bind an approval to one record

For two expenses with the same amount, the amount alone cannot identify the one to reimburse.

1. Add `"recordSelection": true` and `"fields": ["id", "amount"]` to the `expenses` read operation. The source must have change tracking enabled.
2. Add `"sourceOperation": "expenses"` to the `reimbursement` operation above. Both operations must use the same app. Keep `approvalRequired` enabled. Grant the independent reviewer both `app:mcp_expenses:mcp:reimbursement.review` and `app:mcp_expenses:mcp:reimbursement.approve`.
3. Reconnect after updating the policy. From `list_own`, select one result and pass its exact `record` object, including the version, to `create_own`. Send the returned `proposal` privately to the [reviewer](../../cli/README.md#review-a-proposed-record).
4. The reviewer signs in separately and runs `goverun approvals review < proposal.json`. Check the requester, original record, proposed values and server. Approve with the review fingerprint or reject the request.

Core rechecks the source, both accounts and the proposal before committing. A source change requires a new proposal. Matching field names must have matching values. The effect ledger permits one creation per source row and destination entity in that installation. A busy source table can temporarily block a versioned read. Retry after concurrent writes finish. A creation here records a request. Any external payment needs its own controls.

### Run a delegated task

An operator can register a workload that accepts Responses function calls. Core sends a fixed instruction to an approved endpoint, validates each proposed call and executes the authorized operation. In this example, Finance asks Travel for a policy check. Only Travel receives the permitted amounts. Finance returns a configured outcome.

```json
[
  {
    "policy": "pilot", "agent": "finance", "entry": true,
    "endpoint": "https://finance.example.com/v1/responses", "model": "finance",
    "instructions": "Ask travel for a policy check.",
    "children": ["travel"], "outcomes": ["review", "compliant"]
  },
  {
    "policy": "pilot", "agent": "travel",
    "endpoint": "https://travel.example.com/v1/responses", "model": "travel",
    "instructions": "Check the employee's expenses against the travel policy.",
    "operations": ["expenses"], "outcomes": ["review", "compliant"]
  }
]
```

Replace the example endpoints and models. For bearer-authenticated endpoints supply a separate workload-only `token` in each entry of the private Secret. Restrict network access to the approved destinations. Disable independent tools, downloads, credentials, persistent history and cross-user memory on the workload. Qualify its storage and model provider before sending any data. Core does not police a provider's internal actions or guarantee that its verdict is correct.

The workload connects to the model provider. Give it a dedicated workload identity or use an authenticated model gateway on your infrastructure. Verify that both the assistant and the workload can complete a request with the developer’s machine offline.

Each workload has a separate principal with no roles by default. Allow invocation through the chain and grant each participant only the underlying rights it can delegate.

```sh
goverun roles create finance_check app:mcp.pilot.finance:invoke app:mcp.pilot.travel:invoke
goverun roles assign finance_check "$EMAIL"
goverun roles create finance_delegate app:mcp.pilot.travel:invoke app:mcp_expenses:invoke \
  app:mcp_expenses:expense.read.own app:mcp_expenses:mcp:expenses.read
goverun roles assign finance_delegate agent+mcp.pilot.finance@localhost
goverun roles create travel_read app:mcp_expenses:invoke \
  app:mcp_expenses:expense.read.own app:mcp_expenses:mcp:expenses.read
goverun roles assign travel_read agent+mcp.pilot.travel@localhost
```

Call `invoke_agent` with `{"agent":"finance"}`. The endpoint must return a single proposed function call or an allowed final message per turn. Core supplies function outputs on the next request. Tasks are read-only by default and bounded to four levels, twelve turns and sixty seconds. Core starts each task with a fresh conversation. The endpoint must isolate its own state. Native internal tools or subagents inside a provider do not acquire a Goverun identity.

To restrict the whole chain to a selected record, add `"sourceOperation": "expenses"` to the Finance entry and enable record selection on the read operation. Pass the original `record` to `invoke_agent`. Core supplies it to each read. A selected task cannot mix operations or inspect separate resources.

### Require an agent check before approval

To let Finance submit a reimbursement for a human decision, start with the [versioned expense and reimbursement operations](#bind-an-approval-to-one-record). Set `sourceOperation` to `expenses` on Finance. Keep Travel as a reader. Replace the reimbursement operation with the following entry.

```json
{
  "policy": "pilot", "operation": "reimbursement",
  "appId": "mcp_expenses", "entity": "reimbursement",
  "fields": [], "createFields": ["amount"],
  "sourceOperation": "expenses", "approvalRequired": true,
  "submitVia": {
    "agent": "finance", "outcome": "compliant",
    "check": { "agent": "travel", "outcome": "compliant" }
  }
}
```

Give Finance the same permission to request a reimbursement as the employee. Keep the review and approval permissions on a separate human account.

```sh
goverun roles assign expense_requester agent+mcp.pilot.finance@localhost
```

1. Apply the policy and reconnect with `mcp:read` and `mcp:write`. Find the task marked `submission` in `list_operations`. Pass `agent`, the exact `record` from `list_own` and a new UUID `requestId` to `invoke_agent`. Reuse that UUID on retries.
2. Core requires Travel to read the selected record and return the configured verdict exactly once as a direct child of Finance. When Finance also returns the configured outcome, Core copies the approved fields from that record into a pending proposal. A different Finance outcome returns only that outcome. Direct `create_own` calls for this operation are denied.
3. Send the returned `proposal` privately to the [reviewer](../../cli/README.md#review-a-proposed-record). Core shows the original record, values and agent chain. Before creating the request, it rechecks the mandate, the version, each participant’s permissions and any pinned deployments.

Each entry agent can submit one configured operation. The optional `check` requires a specific child verdict. The agent cannot choose the owner, amount or reviewer. The decision creates one reimbursement request and never initiates a payment. This policy governs the MCP operation. Manage direct app writes separately.

### Host an agent on the cluster

Use the [normal app deployment](#deploy-an-app). The agent must accept `POST /v1/responses` on port 8080, suspend for client-executed functions and accept their results. Deploy an HTTP-only image without database credentials. Do not grant users direct invocation of the hosting app.

Run a stateless service with its own tools disabled. Core supplies the allowed functions on each turn. The service must return one function call or one permitted outcome, then accept the function result on the next turn. Verify this behavior before connecting real data. Support for MCP or a `/v1/responses` route alone is insufficient.

| Supported service | Configuration for delegated submissions |
| --- | --- |
| OpenClaw 2026.12.17 | Use the Responses endpoint with one allowed function per role. |
| Custom service using Vercel AI SDK 7.1.18 | Run one model turn per request and return function calls to Core. |

Support covers delegated submissions through these services. You supply the model connection. The bundled chart includes neither an Amazon Bedrock gateway nor its client certificates.

We tested on K3s 1.34.13 with gVisor and OpenShift 4.22.26 with Kata. The operator ran 2 replicas per role and supplied a workload chart with `--chart` during [deployment approval](#deploy-an-app). Both configurations used mutual TLS to an operator-managed Bedrock gateway.

- **OpenClaw** used a local TLS proxy in the connector, a client certificate mounted from a Secret and a 6 GiB memory limit per agent container. We used independent MCP clients for the load test.
- **The AI SDK service** connected directly to the gateway with a mounted client certificate. ChatGPT Pro and Claude Pro used this service in the web tests.

Size timeouts for the full queue and model latency. With 200 simultaneous requests and 8 active chains per Core replica across 2 replicas, OpenClaw took 171 s at p95 on K3s and 120 s on OpenShift to return a pending proposal. This excludes human review time.

The tested OpenShift configuration ran without a seccomp filter inside the Kata guest. If your policy requires an in-guest filter, exclude this configuration.

The tenant network policy denies outbound connections by default. If inference runs elsewhere, the cluster operator must allow only the approved model destination and port for the agent pods. Size the workload for the selected runtime. Use multiple replicas only if any replica can resume the next turn from the supplied input.

After `goverun deploy`, the operator checks the approved deployment ID and its image. In the corresponding agent entry, replace `endpoint` and `token` with this field, using your own IDs.

```json
{
  "workload": {
    "appId": "travel_agent",
    "deploymentId": "04707a92-e4c0-49bf-a11f-dbb22f54ff83"
  }
}
```

Roll out the new policy to all Core replicas. The agent uses the existing workload mTLS route. Core sends no employee ticket to it. This activation is reserved for delegated use, including after a policy rollback. A replacement deployment needs a new approval and pin, even with the same image digest. Use a new deployment to return to ordinary application access. Upgrade all Core replicas and the operator before enabling this feature.

### Limit what a task can inspect

A task may inspect a file size, an owned workflow's latest status or the availability of one action. Add a `resources` array to the agent entry. For example, grant `app:mcp_expenses:invoke`, `app:mcp_expenses:mcp:document.inspect` and `app:mcp_expenses:files:read:own` to every principal in a file inspection.

```json
[
  { "name": "document", "appId": "mcp_expenses", "read": { "kind": "fileSize" } },
  { "name": "travel", "appId": "mcp_expenses", "read": { "kind": "workflowStatus", "workflow": "5e8a68aa-1ec3-4877-8f77-c64b89757042" } },
  { "name": "review", "appId": "mcp_expenses", "read": { "kind": "actionAvailable", "action": "review" } }
]
```

Each entry needs its own `app:APP:mcp:NAME.inspect` permission and `app:APP:invoke`. Action availability also requires `tool:list_actions`. The client selects its own file via `fileId` on `invoke_agent`. The agent can only propose `inspect_resource` with a configured name. File content, workflow inputs, outputs, errors and action execution remain outside these projections. `list_operations` returns the input requirements in `tasks`.

### Size agent calls for bursts

Each Core accepts 128 concurrent `invoke_agent` requests by default. Up to 32 can run at once. The rest wait for up to eight seconds within a 60-second total budget. Set `mcpLimits` in your tenant values to match the capacity of your agents and model provider.

These limits apply per Core replica. Two replicas with `concurrency: 8` can run up to 16 chains when requests reach both replicas. Account for the busiest replica when sizing the queue. Scaling Core can increase load on the same agent pods.

For the [OpenClaw configuration](#host-an-agent-on-the-cluster), we used these limits on each of 2 Core replicas. All 200 concurrent requests returned a proposal on both clusters. Each client kept its connection open until Core responded. Measure queue time with your own model and workload before choosing limits.

```yaml
mcpLimits:
  maxInFlight: 256
  concurrency: 8
  queueTimeoutSeconds: 220
  timeoutSeconds: 270
```

Set client and ingress timeouts above the total budget. For OpenShift ingress classes named `openshift-*`, including dedicated controllers, Helm sets the Route timeout to the total budget plus ten seconds. After a rollout, verify `/ready` over the private network and check OAuth discovery from the assistant's network. A full replica or an expired wait returns `Agent capacity reached`. A waiting request stays in the receiving Core's memory and holds no database connection. A restart can interrupt it. Never replay an ambiguous outcome automatically.

Core checks the caller's grant and permissions again before starting the chain. The chain has at most 60 seconds to run, including calls to child agents. Increasing the wait budget does not extend grants or execution time.

Once Core returns a pending proposal, PostgreSQL holds the request for review. In failover tests, an independent reviewer could approve the same proposal after a Core replacement or a database promotion. Repeating the approval created no second record.

Use 1–1,024 requests per replica, 1–128 running calls up to `maxInFlight`, and a total budget of 1–300 seconds. Set the wait below the total budget. Zero disables waiting. Test with your own clients and tools before choosing a timeout.

### Verify a client before rollout

1. Sign in as two employees with separate grants. Run the same `list_own` operation and compare each response with that employee’s records.
2. Check that a read-only grant cannot create a record. If the client requests write access, verify the consent screen and the scopes actually granted.
3. For an approval policy, verify that a pending request creates no record. Reject self-approval and changed values. Repeat an approved decision and verify a single committed change.
4. Revoke the grant in Core. Verify that the next request fails with HTTP 401 and the client cannot refresh that grant. Repeat these checks when upgrading a client or changing a provider.

### Review a connection

```sh
goverun connections
goverun connections revoke "$ID"
goverun connections trace "$TRACE" --json
```

The first two commands manage your own authorizations. For tenant-wide inventory and targeted or bulk revocation, use [the administrative commands](../../cli/README.md#manage-connections-across-a-tenant). Disconnect in Core even if you already signed out of the assistant. Trace lookup requires `admin:audit.read`. Use the trace from the HTTP response to inspect the subject, grant, policy, execution chain and decisions. A valid grant proves which authorization was used. Only a committed write proves a data change.

For a successful managed `list_own` read, the `mcp.business` event records `projection`, `record_ids` and `row_count` from the authorized query. Treat these identifiers as sensitive audit data. The event proves which records Core selected. It cannot confirm delivery to a person or subsequent use by a provider.

## Review an ORM deployment

Use the same Goverun release for the CLI, operator and Core. The tenant must have delivery enabled, a certificate for `claims` and a separate operator identity. Start with a new app ID. Run your migrations on a development database, then [inspect the schema and set column access](../../cli/README.md#use-your-own-app).

**Developer.** With `admin:workloads.deploy:claims`, run `goverun deploy` from the [linked checkout](#deploy-from-your-checkout). For schema inspection without Docker, supply `GOVERUN_DEV_DATABASE_URL` for the migrated development database, or reuse its saved connection. Keep credentials outside Git. The CLI submits the inspected schema and access policy with the resulting image digest. Core generates its own database changes.

**Reviewer.** Sign in separately with `admin:workloads.approve:claims`. Check the old and proposed scopes, columns, references, import digest and image digest. Confirm which records are shared with the business owner. A catalog and a table of confidential orders can have the same SQL types. Goverun cannot infer which one should be private. Reject unclassified data or a policy you cannot justify. Use the deployment ID printed by the developer’s command. Copy the full plan hash from your review. Use `reject` instead of `approve` to decline.

```sh
goverun review "$ID" --server https://core.example.com --app claims
goverun approve "$ID" --plan "$PLAN" --server https://core.example.com --app claims
```

**Platform operator.** Bootstrap the tenant with `--app claims`. Keep the approved image in a private operator directory. Use the `tenant` flags from [Install a tenant](#install-a-tenant). The operator uses their own administrator identity and cluster credentials. Use the reviewed deployment ID, digest without the `sha256:` prefix and [trusted app directory](#approve-the-image).

```bash
mkdir -p claims
printf '{"image":"registry.example.com/team/claims@sha256:%s"}\n' "$DIGEST" > claims/workload.json
token=$(goverun login --server https://core.example.com)
goverun operator "${tenant[@]}" sync ./claims --deployment "$ID" \
  --source-sha256 "$(goverun source-hash "$TRUSTED_APP_DIR")" --token-file "$token"
```

Core checks the digest, parent revision and current permissions. Approval expires at the earliest of 15 minutes after submission and the participating access tokens’ expiration times. Revoking a bound session prevents activation. To stop a pending deployment, revoke the relevant deployment permission or disable the account. Core generates the supported schema changes in one transaction. The operator rotates the SQL password and checks the rollout, ready pods and service endpoints before enabling the revision. A failed rollout leaves access closed. Check the deployment status and the applied revision before submitting a fresh plan. Never replay a developer’s SQL on the tenant database.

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

Use three worker nodes in separate failure domains and install [CloudNativePG](https://cloudnative-pg.io/docs/1.29/installation_upgrade/) on the cluster. For OpenShift, use an operator deployment compatible with the namespace UID range. Our test ran two CloudNativePG 1.29.3 controllers on separate workers under `restricted-v2`. We removed the fixed UID and GID from the upstream controller manifest so OpenShift could assign the UID. Choose this profile for a new tenant. Run `"${bootstrap[@]}" --enroll --replicated` for native accounts or `"${bootstrap[@]}" --replicated` for OIDC, then append these settings to [tenant.yaml](#configure-https). Use the same [Helm command](#install-and-verify) as the base profile.

```yaml
cloudNativePG: true
replicatedCore: true
database:
  enabled: true
  storage: 50Gi
  apiCidrs: ["192.0.2.1/32", "192.0.2.2/32"]
```

Replace the example addresses with the exact Kubernetes API Service and endpoint IPs as `/32` or `/128` networks. The chart includes the [CloudNativePG cluster](./chart/charts/goverun-database/values.yaml) and uses a pinned PostgreSQL 16 image with pg_cron, pgmq and pgaudit. Writes require one synchronous replica. Store business files in PostgreSQL.

```bash
"${k[@]}" wait --for=condition=Ready cluster.postgresql.cnpg.io/pg --timeout=10m
"${k[@]}" get pods,clusters.postgresql.cnpg.io
```

Expect two Core pods and three ready PostgreSQL instances. Each Core checks its own session on the primary before reporting ready. Only one Core leases queued jobs. If both standbys are unavailable, commits wait for a synchronous standby to return. Application deployments default to one replica. For a stateless app, include `--replicas 2` on every operator sync and budget for both connection pools. Developers still use `goverun deploy`.

If the primary fails, reads and writes can be interrupted while CloudNativePG promotes a replica. Verify the result of an unconfirmed write before retrying. Test with your own ingress, storage and worker failure domains. The build controller is separate from application availability. Restarting it discards unpublished images held in temporary storage.

On an existing tenant with a separately managed database, keep `database.enabled` off. Never change database ownership or switch profiles during an upgrade.

#### Scale Core with CPU demand

On a replicated tenant, enable the [Kubernetes HorizontalPodAutoscaler](https://kubernetes.io/docs/concepts/workloads/autoscaling/horizontal-pod-autoscale/) on Kubernetes or OpenShift. Keep the existing database settings and merge these values.

```yaml
autoscaling:
  enabled: true
  minReplicas: 2
  maxReplicas: 3
  targetCPUUtilizationPercentage: 70
database:
  maxConnections: 322
```

Provide the `metrics.k8s.io` API, a CPU request for the Core container and one schedulable worker per replica. Check `kubectl get hpa core` in the tenant namespace. The controller measures Core CPU. It cannot move requests already waiting on a replica or detect a slow model from CPU alone. Size the minimum for the first burst. Maintenance suspends scaling and sets Core replicas to zero.

Budget at least `38 + 71 × (maxReplicas + 1)` PostgreSQL connections for autoscaling. Each Core can use 50 gateway connections, 20 pool connections and one election session. This leaves room for one draining replica and 38 other connections. With a separately managed database, raise its actual limit first. Helm checks the configured budget and each new Core verifies the primary's live limit at startup.

<details>
<summary>Grant access to PostgreSQL tables</summary>

For a manifest-based app, follow [Deploy an app](#deploy-an-app). Keep a reviewed copy of `manifest.json` in the operator directory and save the approved image reference and allowed columns in `tasks/workload.json`. Include `--app tasks` in bootstrap to provision its certificates.

```json
{
  "image": "registry.example.com/team/tasks@sha256:<digest>",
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
"${op[@]}" sync ./tasks --deployment "$ID" --source-sha256 "$SOURCE" --token-file "$token"
```

Assign users the `app:tasks:invoke` permission and the appropriate `app:tasks:tasks.read.own`, `app:tasks:tasks.create.own` and `app:tasks:tasks.update.own` permissions. Installing an app grants no automatic data administration rights.

Use `sync` for each new request. Once Helm submits the workload, the operator waits up to 330 seconds for the reviewed pods and Service endpoints. If the Kubernetes API becomes unavailable during this check, keep the operator running. It repeats the checks without replaying the approval or migration. A Helm release can show `deployed` while access is still closed. Check the original request with `goverun status`.

If the operator exits, the lock changes or the deadline expires, verify the deployment and route before taking any action. Check for a running operation before clearing a stale `rootcx-onprem-operation` ConfigMap. It serializes deployments and backups. To close access and remove the workload while retaining its data, run `"${op[@]}" revoke tasks`.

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

For a manifest-based app with operator-approved grants, add `--direct` to bootstrap to issue the dedicated certificates and set `directApi: true` in `tenant.yaml`. Keep this option on subsequent upgrades and renewals.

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
"${op[@]}" sync ./expenses --deployment "$ID" --source-sha256 "$SOURCE" \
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

- The base profile requests 1 GiB of RAM for PostgreSQL and caps it at 2 GiB. The replicated profile requests 2 GiB per database pod and caps each at 4 GiB. Any replica can become primary. Size for peak concurrent queries, connection pools, maintenance and the audit workload. Verify memory headroom under your own load before rollout.
- Two gateways at 50 connections, two Core pools at 20 and two election sessions reserve 142 of 180 PostgreSQL connections. That leaves 38 for the operator and internal work.
- To tolerate a gateway outage, keep app pools within 50 total connections and 12 per app role. Two pods can use six each. PgBouncer queues additional work.
- Each Core admits up to 256 native JSON calls and forwards 64 at once. A full queue or a wait over eight seconds returns HTTP 503 with `application ingress busy`. The web entry point uses a separate path.

One scheduler acquires messages. Jobs can run again after a failure. Use idempotency keys and check for a committed write before retrying. Measure queue times and throughput under your own workload.

</details>

<details>
<summary>Back up, restore and upgrade a tenant</summary>

Set `profile=base` or `profile=replicated`. Use the same context and namespace variables as the installation commands.

For a released binary, `goverun resources DIRECTORY` exports the matching Helm packages and `images.json` to a new directory. Set `VERSION=$(goverun --version)` for the matching archive filenames. Use OpenSSL 3 with CMS AES-GCM. Keep the decryption key outside the cluster. Save the SHA-256 receipt, immutable images, exact Helm packages, operator configuration and infrastructure certificates separately. Back up ingress configuration and external services with the platform.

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

Prepare a new namespace and a fresh CA directory. For a replicated restore, include the [replication settings](#replicate-core-and-postgresql) in `restore.yaml`, set `recovery: true` inside `database` and add `--replicated` to bootstrap. Repeat `--app` for every restored app. Include `--direct` if your apps use delegation.

```bash
destination=tenant-a-restore
restore_helm=(helm --kubeconfig "$conf" --kube-context "$ctx" -n "$destination")
goverun operator bootstrap --kubeconfig "$conf" --context "$ctx" --namespace "$destination" \
  --pki /secure/tenant-a-restore --app portal --app tasks
"${restore_helm[@]}" install goverun ./goverun-${VERSION}.tgz -f restore.yaml --set maintenance=true
```

Leave `--wait` off this install. With `WaitForFirstConsumer`, the recovery pods bind the empty volumes. Waiting for the volumes before starting recovery can stall the install. Base recovery restores the database and Core secrets and starts Core. It also restores the JWT signing key. Existing bearer tokens may work until they expire. Keep ingress closed through the token lifetime or rotate the signing key before reopening access.

For replicated recovery, wait for the CloudNativePG cluster to be ready and check that cron jobs are disabled before restoring. Set `MANIFEST_SHA256` from the trusted backup receipt.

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
"${restore_helm[@]}" upgrade goverun ./goverun-${VERSION}.tgz --reuse-values --set database.recovery=false --wait
```

Verify a read and a write as a limited user before reopening traffic.

### Upgrade and rotate credentials

Take an encrypted backup and test restoration before upgrading. An older Core may refuse an upgraded database when it does not recognize an applied migration. To return to that version, restore its backup onto fresh volumes with the matching keys. Account for writes since the backup before switching traffic.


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

For the native CLI, follow the [kind test instructions](../../crates/goverun-cli/README.md#tenant-applications). Run `bash tests/distribution/kind.sh` for a base tenant or set `TEST_KIND_MANAGED=1` for CloudNativePG and replicated Core. Both exercises include deployment, revocation and encrypted backup and restoration.

### Additional platform tests

These separate platform suites include a Prisma workload in its own container. Run them from the repository root with a local Docker socket, kind, Helm, kubectl compatible with Kubernetes 1.36, Rust, Python 3.11+, curl, `psql` and OpenSSL 3. They build the native CLI or use the executable at `GOVERUN_TEST_CLI` if you set an absolute path. Only the full enterprise suite also uses Node.js and npm on the host for its Playwright test of the Next.js application. Use a fresh output path for each run.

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
