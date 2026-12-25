# Native Goverun CLI

This crate builds the native `goverun` executable and bundles its resources. The repository no longer builds or publishes a CLI package on npm. Existing npm installations keep their original entry point until users switch. Check `command -v goverun` on Unix or `Get-Command goverun` in PowerShell after installation. Running the native binary requires neither Rust nor Node.js.

## Developer checks

From the repository root, use a recent stable Rust compiler, the platform's C toolchain for dependencies and Git.

```sh
cargo build --locked -p goverun-cli
cargo test --locked -p goverun-cli -p goverun-local
cargo clippy --locked -p goverun-cli -p goverun-local --all-targets -- -D warnings
cargo fmt -p goverun-cli -p goverun-local --check
```

### Working from source

From the repository root run `./goverun --version` or `./goverun.ps1 --version` on Windows. The source launcher uses Cargo and the `checkout` feature. `./goverun create portal` creates `apps/portal`. The `inspect portal` and `deploy portal` shorthands use that folder if it exists. You can also use `./goverun create portal static` or `./goverun create portal next` to choose a template.

The source launcher keeps Compose state in the checkout's `.goverun` directory and uses the existing `COMPOSE_PROJECT_NAME`, defaulting to `goverun`. Sessions still use the user profile. With the default development image settings, starting Compose builds the local images. The installed binary uses its own profile and image settings, regardless of the current directory.

### Test environments

The tests use temporary profiles, local HTTP listeners, isolated Git repositories and a simulated Docker client. They do not need a developer session. Keep `GOVERUN_HOME` outside the project directory. When exercising Docker fixtures, set it to a new temporary directory and use a project name beginning with `gvrtest`. A profile containing organization settings is rejected for fixture views.

The [native workflow](../../.github/workflows/native-cli.yml) runs the tests on macOS, Linux and Windows for ARM64 and x86-64. The offline installer tests use local bytes in place of the network response. They check a first installation, an upgrade, and preservation of the prior executable on checksum and version errors. They do not publish anything.

```sh
sh tests/distribution/native-install.sh target/debug/goverun
```

To check the documented one-liner with real curl, provide OpenSSL and a candidate binary. The [HTTPS test](examples/release/curl.rs) serves the installer and binary on loopback. A temporary certificate is trusted only by the client process. The test checks redirects, an interrupted download, installation, upgrade and rejection of altered bytes.

```sh
GOVERUN_TEST_BINARY="$PWD/target/debug/goverun" cargo test --locked -p goverun-cli --example release curl:: -- --ignored
```

On Windows the HTTPS test starts both Windows PowerShell and PowerShell Core. Each invocation of the system `curl.exe` uses the temporary CA with `--cacert`. The offline test also checks refusal of shared files and directory junctions in a temporary profile.

To test a full set of assembled downloads, set `GOVERUN_TEST_DOWNLOADS` to the absolute path of the distribution directory and `GOVERUN_RELEASE_IMAGES` to the same image manifest used to build it. Select the corresponding binary in that directory. The test verifies the set and serves the assembled installer with the loopback origin and temporary trust settings.

```powershell
$env:GOVERUN_TEST_BINARY = "$PWD/target/debug/goverun.exe"
cargo test --locked -p goverun-cli --example release curl:: -- --ignored
powershell.exe -NoProfile -File tests/distribution/native-install.ps1 -Binary target/debug/goverun.exe
```

## Behavioral coverage

| Area | Verification and limits |
| --- | --- |
| Project links and Git | [Project tests](tests/project.rs) cover origin and name validation, private links, committed file hashing and a dirty tree. |
| Company deployment | [Remote tests](tests/remote.rs) cover noninteractive Git and image deployment, plan confirmation, imports, actions, identities, audit pagination and private sign-in links. [Interactive tests](tests/common/delivery.rs) run the binary in a Unix terminal against a simulated Core. They cover invitations, destination changes, digest selection, concurrent commands, interrupted submissions, ambiguous replies and read-only recovery after the checkout changes. |
| PostgreSQL | [Catalog tests](tests/catalog.rs) exercise old development links, Compose service selection and private errors. [Policy tests](src/inspect/tests.rs) check automatic profiles, restricted imports and synthetic rows. The [live test](../../tests/distribution/catalog.sh) requires PostgreSQL tools and runs a disposable server. |
| Imported schemas | [Database tests](tests/common/orm) use disposable PostgreSQL databases, an independent TLS authority and SQLAlchemy, GORM and Hibernate applications. They verify schema review, updates, refusal of destructive changes, customer mappings, protected actions and audit receipts. |
| Accounts | [Account tests](tests/accounts.rs) exercise existing sessions, script input, permissions, a simulated OIDC provider, passkey callbacks and cancellation. [Interactive Compose tests](tests/common/onboarding.rs) use virtual authenticators with real Core and separate Chromium profiles. These do not replace checks on hardware. |
| Approvals | [Account tests](tests/accounts.rs) preserve decimal and bigint tokens, check the review hash and reject changed selections. The MCP integration suites cover independent decisions and tenant revocations. |
| Application views | [View tests](tests/views.rs) cover filters, permissions, scoped evidence, log overlap, private Docker queries and refusal of invalid responses. |
| Local lifecycle | [Profile tests](tests/lifecycle.rs) verify legacy profiles, explicit reset consent, Docker context and volume ownership, failed shutdown and retry. |
| Local apps | [Compose tests](tests/compose.rs) run real deployments, test revocation and check HTTP and PostgreSQL evidence using temporary projects. |

The [SSO test](../../tests/distribution/native-identity.sh) runs an isolated Docker Compose installation with a [Rust identity provider](../../tests/distribution/issuer) and synthetic users. It validates PKCE, a signed identity token, the single-use callback, role assignment, ambiguous email handling, private session files and local logout. The test also runs the database evidence checks. With `goverun-core:local` already built, run the following from the repository root.

```sh
docker build -t goverun-test-identity:local tests/distribution/issuer
bash tests/distribution/native-identity.sh
```

Pass an absolute path to the executable as the first argument of the script to exercise a release build. Set `GOVERUN_BUILD_CORE_IMAGE` to its matching local image. The test runs the executable with an empty PATH and no existing profile.

### Distribution checks

The shell entry points accept an optional path to the native executable. Omit it to test the binary built by Cargo. The checks use the same Rust harness as CI. They require the development images and tools described below. Running the installed CLI itself does not require the test harness.

| Previous coverage | Native checks |
| --- | --- |
| Distribution checks, interactive Git delivery and profile compatibility | `cargo test --locked -p goverun-cli --all-targets` plus the PostgreSQL and Helm checks below |
| Deployment, trial, templates and a second deployment | `bash tests/distribution/package.sh target/release/goverun` |
| Enrollment, rights and recovery | `bash tests/distribution/accounts.sh`. Select the passkey tests with `GOVERUN_TEST_PASSKEYS=1` or the isolated Core test with `GOVERUN_TEST_NO_WEB=1` |
| Browser, transport, load and row visibility | `bash tests/web/verify.sh` |
| PostgreSQL models, migrations, TLS and approved operations | `bash tests/orm/run.sh` |
| Managed sign-in and database evidence | `bash tests/distribution/identity.sh` |
| Operator, encrypted backups and restoration | `bash tests/distribution/kind.sh` |
| Packaging, platform selection and upgrades | `cargo test --locked -p goverun-cli --example release` and the platform installer tests above |

Set `GOVERUN_TEST_CHROMIUM` for the package, web and passkey suites. The ORM suite also includes its browser test when this variable is set. Use the complete Compose command below to run all local cases once. The shell entry points intentionally overlap.

The [terminal tests](tests/accounts.rs) check required fields, hidden input, TOTP enrollment and manual setup on narrow screens. The [catalog tests](tests/catalog.rs) exercise existing source links, Compose service selection and cleanup after a failed startup probe. The [delivery tests](tests/common/delivery.rs) cover approval, interruption and resumption. The Windows tests use the native installer and filesystem APIs.

## Built-in applications

`goverun create` writes a standalone [Rust task list](../../examples/tasks) in a new `tasks` directory. It needs no external tools, no network and no signed-in session. `goverun init` also deploys it to the local installation. Both accept a directory and an optional `--app ID`. Use `--template hello` for the [minimal Rust app](../../examples/hello-rust) without PostgreSQL.

The task list keeps the original manifest, server rendering and row-level access rules. Docker builds the server with Cargo and a locked dependency graph. Its browser script is an ordinary web asset. Neither application container needs a JavaScript runtime. To copy the previous Next.js source explicitly, use `goverun create tasks --template next`. That application's own Dockerfile still installs Node.js dependencies.

Use `goverun create portal --template static` to serve a [static HTML page](../../examples/static) and a Rust JSON API from the same isolated application origin. The browser requests the signed-in user's tasks after the page loads. The [distribution tests](tests/common/package.rs) check a write, redeployment, sign-in renewal and data retention.

For an existing Core installation that accepts frontend archives, `goverun create portal --template vite` copies the legacy [React starter](../../starter) with its `.goverun-static` marker. Its own Docker build uses Node.js. Core installations with isolated application origins reject frontend archives on the Core origin. Use the static template for these installations.

[Task list checks](tests/common/tasks.rs) exercise a real local installation with two accounts, session exchange, SSR, changes of role, revocation and SQL audit. Set `GOVERUN_TEST_CHROMIUM` to a local Chrome or Chromium executable on Unix to include form submission, access denial, completion and page reload in a fresh headless browser profile. The CI Compose job enables this check.

## Local guide

Use `goverun guide` from an interactive terminal after local setup. `--no-browser` prints private one-time links for manual opening. The menu can deploy an existing project with confirmation, or run the Expenses sample from a temporary source directory. Use `goverun example expenses` to keep an editable copy instead. An existing Expenses deployment can be opened from the menu without replacing its data. The optional second account's session stays in memory. The terminal keeps the administrator session.

## Bundled resources and image selection

`goverun skill install` copies the skill and its references to a new `~/.agents/skills/goverun` folder. To select a different agent, supply its destination folder. Existing folders are never overwritten. The skill uses the native `goverun ready` check.

`goverun resources DIRECTORY` creates a standalone copy of the skill, licenses and the matching tenant, database and workload Helm packages. Neither export requires Helm. Cargo creates the chart archives from an explicit list of files at build time and rejects new templates until reviewed.

For a distribution build set `GOVERUN_RELEASE_IMAGES` to an absolute path to the release image manifest. The JSON fields `core`, `sql`, `connector` and optional `builder` each contain a full registry reference ending in `@sha256:` and 64 lowercase hexadecimal digits. This input pins the Compose and Helm resources together. Keep the builder for Git deployments. The exported directory also contains `images.json` for this build. A development build leaves release image fields in the charts empty.

```sh
export GOVERUN_RELEASE_IMAGES="$PWD/images.json"
cargo build --locked --release -p goverun-cli
sh tests/distribution/charts.sh target/release/goverun "$GOVERUN_RELEASE_IMAGES"
```

The check uses Helm and jq locally. It compares all image references, verifies the nested database chart, and renders each package without connecting to a cluster.

## Building a distribution

The [native distribution workflow](../../.github/workflows/native-distribution.yml) stages binaries on the matching OS and CPU. Direct runs and pull requests that change packaging rehearse the build with non-routable image names. It has read access and cannot publish a release. For production, the caller must provide an artifact named `image-pins` containing the verified multi-architecture `images.json` and set `release` to true.

For Windows distribution builds the workflow sets `-C target-feature=+crt-static` in the Cargo target flags and uses an explicit `--target`. This links the Visual C++ runtime into the CLI. Assembly checks both Windows binaries with LLVM and rejects imports of the separately installed runtime or Node.js.

Use the same image manifest and commit on all six systems. For example, on a Mac run the following in a fresh checkout after setting `GOVERUN_RELEASE_IMAGES` as above.

```sh
cargo build --locked --release -p goverun-cli --bin goverun --example release
cargo test --locked --release -p goverun-cli --all-targets
sh tests/distribution/native-install.sh target/release/goverun
target/release/examples/release stage target/release/goverun staged
```

The [release utility](examples/release.rs) is a build tool. It checks the candidate's version and extracts the packaged Helm archives and image manifest with an empty PATH. It writes the binary and a JSON receipt to a new directory. Collect the contents of all six staging directories in one `candidates` folder, preserving the filenames. On the assembly host, keep the same manifest and use a new output directory.

```sh
cargo run --locked -p goverun-cli --example release -- assemble candidates dist
cargo run --locked -p goverun-cli --example release -- verify dist
```

Assembly rejects a missing, repeated or changed binary and inconsistent receipts. The output contains six binaries, three Helm packages, `images.json`, `install.sh`, `install.ps1` and `SHA256SUMS`. Both installers use the exact version and SHA-256 digests of the binaries they install. The receipts and checksum list check consistency. Authenticity depends on release provenance and a trusted source for the installer. Only publish a verified output directory.

The [release workflow](../../.github/workflows/release.yml) prepares production downloads only for a manual build on `main`. Give the CLI and the three source charts a new matching version before release. On a version tag the workflow retrieves the successful build for the same commit, recalculates the manifest and attests all thirteen assets and the four image indexes. It publishes the tested files to GitHub Releases. It also checks the public installers against the attested checksums and runs installation and upgrade on all six systems. The `verify_only` input checks the latest public release without publishing.

The release utility can also produce the list of attestation subjects with `cargo run --locked -p goverun-cli --example release -- subjects dist`. This operation requires all four images under `ghcr.io/rootcx/goverun` and rejects rehearsal pins. It does not sign or publish anything.

## Application handoff

The native `goverun ready` command implements the [skill's handoff check](../../skills/goverun/SKILL.md). Run it from the application directory with the binary installed outside that directory. It launches the same native binary in fresh processes. It removes temporary Goverun and Compose settings and only forwards the development URL to an explicit `--link` operation. The check confirms the signed-in administrator separately from the disposable trial. It does not deploy to the developer's running project.

## Local deployment checks

Use a local Docker Engine with Compose and Linux containers. Build the two development images first. The default names below are local tags. Use unique tags and the corresponding build variables if you already have images using these names.

```sh
docker build -t goverun-core:local .
docker build -f docker/Sql.Dockerfile -t goverun-sql:local docker
# On Unix set this to a local Chromium or Google Chrome executable.
export GOVERUN_TEST_CHROMIUM=/path/to/chrome
cargo test --locked -p goverun-cli --test compose -- --ignored --test-threads=1
```

The [account scenarios](tests/common/members.rs) cover invitation cancellation, MFA, permission changes during a web session, credentials after recovery, audit, persistence and a separate Core installation without a web domain. Set `GOVERUN_TEST_SCALE=1` to add 200 synthetic accounts, including 100 writers with separate rows, 50 viewers and 50 people without access. Set `GOVERUN_TEST_BINARY` to an absolute path for tests of a prebuilt executable. The harness makes a private copy for each project.

The [distribution test](tests/common/package.rs) exercises template files, the skill, trial cleanup, redeployment and isolation. With Chromium enabled it checks binary uploads, multipart forms, SSE, WebSocket echo and revocation. A [second test](tests/common/member_load.rs) enrolls 200 users and compares 800 HTTP responses with PostgreSQL evidence across the Rust task list and a SQLAlchemy application. It verifies connection reuse, 250 denied requests and 50 writes attributed to the correct owners.

Set `GOVERUN_TEST_PRISMA=1` to include the optional [Next.js and Prisma application](../../tests/orm/procurement). This third-party example needs Node.js inside its own container. You can also select it when starting the native workflow manually. The default tests leave it out.

The [SQLAlchemy browser check](tests/common/orm/expenses.rs) runs the existing Expenses model in two independent Chromium profiles. It verifies private rows across 40 concurrent read pairs, role changes, revocation and the audit log.

To run the HTTP and Docker checks without a browser, omit the variable and add `--skip passkey_ --skip browser_row_permissions` to the test arguments. The tests use randomly named projects, separate ports and temporary profiles. They remove their own deployments, databases and application tags. The two base images and Docker build cache remain available. The PostgreSQL test uses the existing Python web application as an example of a third-party workload. Its dependencies live in that application image.

The host embeds the base Compose definition. `GOVERUN_BUILD_CORE_IMAGE` and `GOVERUN_BUILD_SQL_IMAGE` select the images at compile time. Release builds should use immutable digests. The [local operator](../goverun-local/src/main.rs) and container probes run as Rust executables inside the Core image. Core continues to ship its own Bun runtime for integrations. The operator does not run Bun. Production organization profiles use the signed operator path. Temporary trials and explicitly selected test fixtures use separate, disposable accounts.

## Core integration

The [Core integration workflow](../../.github/workflows/assistant-contract.yml) builds Core and the CLI separately. With Docker, Python 3, `psql` and Core's Bun executable available, run the following from the repository root. Set `BUN_PATH` if Bun is outside `PATH`. The test harness provisions disposable tenants. The terminal test gives the CLI an empty executable search path.

```sh
cargo build --locked -p rootcx-core --bin rootcx-core
cargo build --locked -p goverun-cli
python3 -B tests/mcp/native_accounts.py
python3 -B tests/mcp/admin.py
python3 -B tests/mcp/records.py
python3 -B tests/mcp/submissions.py
python3 -B tests/mcp/verify.py
```

## Interactive setup

Run `goverun` in a terminal to start Docker Compose, install on an existing Kubernetes or OpenShift cluster, or connect to an organization. `goverun up` offers the three installation paths. Existing scripts can keep using `up --stdin`.

For a cluster, have kubectl, Helm and OpenSSL available. Select a trusted kubeconfig and context. Use the guided profile for a new organization with passkeys, gVisor or Kata, and independent source approval. A Helm values file supports a custom network, SSO or replication. The installer asks before inspecting cluster resources, preparing credentials and installing the reviewed chart. Keep the tenant PKI directory private and outside the app repository.

The Unix terminal tests use a private kubectl fixture and check both profiles. With `GOVERUN_RELEASE_IMAGES` set to a test manifest, run `cargo test --locked -p goverun-cli --test remote setup:: -- --include-ignored` for real OpenSSL certificates and Helm client previews. No cluster is required.

## Tenant credentials

Use `goverun operator bootstrap --help` for the noninteractive command. Supply a single trusted kubeconfig, a context, a dedicated namespace and a private PKI directory. Keep an encrypted backup of that directory for renewals. A namespace UID binds each directory to one tenant. The command keeps existing authorities and enrollment keys and refuses simultaneous renewals. It invokes kubectl and OpenSSL for tenant setup and Helm for managed PostgreSQL.

Run `sh tests/distribution/cluster.sh "$PWD/target/debug/goverun"` with Helm, OpenSSL and jq. Kubernetes and Helm writes go to a temporary fixture. OpenSSL checks the generated certificates and Helm reads the packaged charts locally.

## Tenant inventory

Run `goverun operator --kubeconfig FILE --context NAME --namespace NAME inventory` as the tenant operator. The JSON report separates active registrations, pending changes, agents, desired images and running containers. It matches Pods to Deployments by owner UID through ReplicaSets. A terminating or orphaned container can still appear in the report. The query runs in a read-only transaction against the tenant PostgreSQL service or its CloudNativePG primary. Failed queries or missing list permissions produce no partial report.

## Tenant applications

Select a dedicated namespace with `goverun operator --kubeconfig FILE --context NAME --namespace NAME` and append one of these commands. The tenant operator needs kubectl and Helm, access to the tenant workloads and a separate Core operator session for deployment.

- `deploy DIRECTORY --token-file FILE` installs the reviewed package in a tenant that accepts external images. Use `--direct-policy FILE` for explicitly approved API routes.
- `sync DIRECTORY --token-file FILE --deployment UUID` checks the pending deployment and image digest. Include `--source-sha256 HASH` from an independent checkout when required. For reviewed ORM revisions, only supply the image in `workload.json`. Core supplies the approved schema.
- `revoke APP_ID` denies pending requests, closes application access and removes the workload release.

Both deployment commands accept `--replicas 1|2` and a trusted `--chart PATH`. Two replicas require separate schedulable nodes. The CLI checks pod readiness, placement behind the Service, the operation lock and live authorization before enabling access. After a rollout failure, inspect inventory and the deployment journal before retrying.

[The integration test](tests/common/kind.rs) creates a disposable kind cluster with two workers on a local Docker Engine. It exercises enrollment, permissions, a repeated submission, independent approval by an operator, two replicas, HTTP sign-in and withdrawal of access, audit, SQL registration, direct policy and revocation. It uses a fresh kubeconfig. Run this only on a host where temporary privileged Kubernetes node containers are appropriate. It needs Bash, kind, kubectl, Helm, OpenSSL and Docker with platform-specific image export. First build the Core image as described above.

```sh
docker build -t goverun-connector:local deploy/onprem/connector
docker build -t goverun-expenses:local examples/onprem-governance/apps/expenses
bash tests/distribution/kind.sh
```

Use `TEST_CORE_IMAGE`, `TEST_CONNECTOR_IMAGE` and `TEST_EXPENSES_IMAGE` for alternate local tags. The script pulls the pinned PostgreSQL and Kubernetes node images if needed. The Python interpreter in the Expenses image belongs to that example application.

## Tenant monitoring and audit

Run `goverun operator recover --kubeconfig FILE --context NAME --namespace NAME` followed by an export command. Both commands print a single JSON receipt.

- `metrics --textfile health.prom` atomically updates the Prometheus textfile with the desired and ready replicas, plus a timestamp. On CloudNativePG, a failed SQL probe reports `rootcx_tenant_sql_probe_success 0` for the tenant and omits the unavailable counts.
- `audit --output audit.cms --certificate recipient.pem` streams the audit, HTTP requests, governance evidence, deployments and revisions through OpenSSL 3 CMS encryption. Use a new destination. Keep the receipt with the encrypted file size and SHA-256 digest separately. The application contract is omitted from deployment rows.

The kind test checks the metrics file, decrypts the export with a disposable key and checks the deployment against the recorded trace. The [managed database tests](tests/common/recovery.rs) simulate a lost database probe, an interrupted query and an encryption failure.

### Encrypted backups

Use the same recovery prefix followed by `backup DIRECTORY --certificate recipient.pem`. Choose a new directory on protected storage. Keep the matching key outside the cluster. Retain the exact images and Helm packages separately.

For a single-replica tenant, schedule downtime. Core and PostgreSQL are stopped and both volumes are mounted read-only under their own workload identities. The connector image supplies BusyBox tar. OpenSSL encrypts each stream as it arrives on the operator's machine. The CLI starts PostgreSQL and then Core again. The receipt gives the checkpoint, write pause duration and total encrypted size.

For replicated Core with CloudNativePG, the CLI takes an online logical snapshot, checks active application logins and excludes temporary sessions, invitations, access tickets and build payloads. Save the manifest SHA-256 from the JSON receipt independently. An interrupted export may leave files in its destination. Only use a backup with a successful receipt.

### Restore into an empty namespace

Use the [on-premises runbook](../../deploy/onprem/README.md#restore-to-a-new-namespace) to fence the source site, close ingress and prepare a fresh namespace with new certificates. Use the same image versions, matching Helm packages and sufficient storage. Set `maintenance=true` when installing the target. For replicated Core, also disable scheduled jobs with the database recovery setting.

Use `goverun operator recover` with the **destination** kubeconfig, context and namespace followed by `restore DIRECTORY --certificate recipient.pem --key recipient.key --tenant-chart TENANT.tgz --workload-chart WORKLOAD.tgz`. Include `--manifest-sha256 HASH` from the independent backup receipt for a replicated restore.

Use private encrypted temporary storage with enough free space for decrypted and uncompressed files. The CLI authenticates the archives and checks both target volumes before writing. A single-replica restore brings Core back up with the archived JWT signing key. Keep ingress closed through the lifetime of prior bearer tokens or rotate that key before cutover. A replicated restore leaves both Core and scheduling suspended for review. Review the tenant, its grants and queued work before reopening access.

The kind test checks restoration from a damaged and a valid archive, Service addresses, audit traces and session revocation. Simulated CloudNativePG tests also exercise incomplete exports, an active scheduler, an occupied database and failure during decryption.

Set `TEST_KIND_MANAGED=1` when running `bash tests/distribution/kind.sh` to test the replicated profile. This uses a third worker, installs the pinned CloudNativePG controller in the temporary cluster and runs three PostgreSQL instances for each of the two test namespaces. Allow sufficient memory for both tenants. In addition to the base prerequisites, have curl, jq and shasum available. Use `TEST_KIND_CNPG_MANIFEST` for a local copy of the exact operator manifest. The test checks its digest in either case.

## Before publishing a native version

Run the full matrix on the project runners with a new version and matching image digests. Check the Windows installers from both Windows PowerShell and PowerShell Core. After publication, verify the release assets and both public download commands. A local rehearsal with offline downloads cannot establish that the public URLs are serving the new release.
