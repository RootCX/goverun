# Governance model

Your organization decides who can use an app, which data they can access, and what agents can do on their behalf. Goverun enforces those decisions at deployment, on requests to the server, and in PostgreSQL.

## 6 governance requirements

| Requirement | What you can verify | Primary control layers |
| --- | --- | --- |
| **Visibility** | Which apps and agents are deployed, and where? | [Runtime](#runtime) |
| **Identity** | Who made the request, and on whose behalf? | [Identity](#identity) · [Actions](#actions) |
| **Permissions** | Who can use an app, read a record, or call a tool? | [Authorization](#authorization) · [Data](#data) · [Actions](#actions) |
| **Data control** | Where does data live, and which services can an app reach? | [Runtime](#runtime) · [Data](#data) · [Actions](#actions) |
| **Enforcement** | Which rules still apply if your app skips a check? | [Authorization](#authorization) · [Data](#data) · [Actions](#actions) |
| **Accountability** | Who changed what, when, and on whose behalf? | [Identity](#identity) · [Data](#data) · [Actions](#actions) |

## 5 control layers

### Runtime

On Kubernetes, each tenant has its own namespace. Each app runs in a separate deployment. [Network policies](./deploy/onprem/chart/templates/network.yaml) restrict the services each app can reach. Your cluster must enforce those policies.

With [source builds](./deploy/onprem/README.md#enable-source-builds), Core binds the source hash, build ID and resulting image digest to the requesting user and app. The commit ID comes from the client. The hash identifies the submitted bytes and cannot attest to a Git origin or the safety of the code. By default, a tenant with builds enabled rejects external images. Allowing them moves build provenance to your own pipeline.

A tenant can [run builds on a separate Kubernetes cluster](./deploy/onprem/README.md#separate-build-cluster). Only the controller talks to Core and publishes approved images. Treat the entire build pod as untrusted. The platform team controls the isolation runtime, mirrors, registry and build controller. The [isolation profile](./deploy/onprem/README.md#choose-an-isolation-profile) selects whether apps also require a sandbox. The controller holds the candidate image until an independent operator approves a specific deployment ID and digest. A tenant can also require the source hash from a trusted checkout. Build jobs receive no cluster token, registry credentials or database connection. Image approval remains a separate decision.

Core records the requester, operator, image digest and deployment state. It rechecks authorization when publishing the image and again in the transaction that enables the app. For [ORM deployments](./deploy/onprem/README.md#review-an-orm-deployment), the developer proposes a change. A second person verifies the image, schema, access rules and any import. A separate operator applies the approved plan. The operator checks the running revision before enabling SQL access.

The reviewer decides whether a table can be shared. Goverun checks that the approved rule is enforced. It cannot infer confidentiality from a table name or a foreign key.

### Identity

Goverun verifies the caller before forwarding a request. Web apps receive the user’s identity and a short-lived request ticket. For apps with integer user IDs, choose [automatic profiles](./deploy/onprem/README.md#create-private-profiles-on-first-use) for a fresh start or [verified links](./deploy/onprem/README.md#link-an-existing-customer) to preserve existing accounts. The app cannot choose a profile by sending an ID or email address. Creating a profile grants no permissions.

Your app [binds the ticket](./deploy/onprem/README.md#bind-an-orm-transaction) to a database transaction. When the connection pool reuses a connection, the next transaction needs its own binding to access governed rows.

### Authorization

Roles determine who can open an app and which operations they can perform. [Revoke app access](./README.md#permissions-and-audit-logs) and Goverun blocks the user’s next request before it reaches your code. A SQL statement on a bound connection loses access while the current grants, customer link or ORM revision differ from the ticket snapshot. An already authorized statement may finish. Revoke independent API and service grants separately.

### Data

PostgreSQL enforces row policies and column grants on governed tables. Row policies apply even if an ORM query omits the owner filter. Column grants limit the fields the app can read or change.

Version 2 ORM policies add a limit that an ordinary role grant cannot widen. A private row belongs to a verified user, a linked customer or the owner of its parent. A shared table allows reads by authorized users and rejects app writes. For legacy policies, review broad table grants separately. They can extend access beyond an employee’s own rows.

When a table needs a record of every disclosure, enable [protected reads](./deploy/onprem/README.md#protect-a-read-or-transfer). The app loses direct SQL access to that table. An authorized employee requests one record from Core. Core applies row policies and records the selected fields before returning data.

### Actions

Your app defines its business rules. For [delegated tool calls](./deploy/onprem/README.md#agents-and-background-work), Goverun checks the person’s permissions and those of every agent in the chain. Each delegation can narrow access. An agent cannot use its own permissions to grant the caller more access.

A [personal assistant](./deploy/onprem/README.md#connect-an-assistant) connects over MCP with a separate OAuth grant for each employee. Core checks the grant, the current roles and the operations published for that client. An assistant can request an action directly. Hosting an agent is optional.

A [company agent](./deploy/onprem/README.md#run-a-delegated-task) can propose a tool call or ask another approved agent to act. Core executes each call and checks the entire chain. For a hosted agent, the operator also approves the image and pins the deployment. Core keeps each employee’s grant outside the shared process and associates it with the task.

For [agent submissions](./deploy/onprem/README.md#require-an-agent-check-before-approval), you can require a specific agent to check a selected record before a different person approves a new request. Core binds the proposal to the record version and the original delegation chain. A revoked connection, a missing permission or a replaced deployment blocks approval.

For a [controlled transfer](./deploy/onprem/README.md#protect-a-read-or-transfer), an administrator fixes the destination, table and fields for the approved revision. The employee supplies a record key and a request ID. Core reads the record under the employee’s permissions and sends the selected fields over HTTPS. An app session alone cannot authorize the transfer.

## App integration contract

Use your framework’s authentication and transaction hooks. The contract is the same across runtimes. Your app does not need a provisioning endpoint, a privileged database connection or a Goverun SDK.

| Boundary | What the app implements | What Goverun enforces |
| --- | --- | --- |
| HTTP | Listen on `0.0.0.0:8080`. Use the identity supplied through the governed ingress. Keep standalone sign-in separate. | Verify the caller and check app access before forwarding the request. |
| PostgreSQL | Use the injected connection. Start a `READ COMMITTED` transaction. Pass `X-Goverun-Ticket` as a bound parameter to `SELECT pooled.bind($1)` on the same connection before business queries. | Bind one transaction to the subject, app, access rights and active policy revision. |
| Current user | Read the Goverun UUID from `current_setting('rootcx.user_id')::uuid`. For integer ownership, read `rootcx_system.orm_customer_id($1)` with the injected app ID. | Resolve the identity. An absent mapping grants no private rows. The app cannot supply a fallback ID. |
| Profile creation | For new integer profiles, declare permitted initial values with [`provision`](./skills/goverun/references/postgresql.md#automatic-private-profiles) in policy version 2. | Create and link one new profile before issuing the first eligible ticket. Reject conflicting data and keep suspended links closed. |
| Completion | Commit before sending success. Roll back failures and release the connection. Keep private results out of shared caches. | Apply row and column restrictions and record committed writes with their request trace. |

Use `goverun check --trial --probe /api/profile` with a read-only route from your app. For automatic profiles, the trial verifies two committed bindings for the same profile in a fresh installation. Test the response contents, cross-user access and revoked permissions separately. A successful probe covers that route only.

## Audit trail

Goverun records requests and their outcomes. PostgreSQL commits each tracked change and its audit entry in the same transaction. If the write rolls back, so does the audit entry.

| To verify | Inspect |
| --- | --- |
| Who made a request and whether it succeeded | The HTTP request log, `pooled.http_audit` |
| Which record changed, when, and under whose identity | The change log, `rootcx_system.audit_log` |
| What authorized a decision | The decision, permission snapshot and revision in `rootcx_system.governance_evidence` |
| Whether an agent acted for someone | The actor, subject and delegation chain on the binding or call |
| What changed in a policy | Role assignments, identity links, approvals and activations in the governance log |
| Which rows Core selected for a managed MCP read | The business event with the grant, subject, operation, field names, row count and record IDs |
| Which record Core released | The protected read or transfer, field names, content digest and delivery status |

A request can change several records or none at all. Use the change log to verify what the database committed. A failed HTTP response can follow a successful write. An outbound authorization without a response leaves delivery uncertain.

Run `goverun audit --server "$SERVER" --app "$APP" --trace "$TRACE"` with audit permission to correlate events. Core appends evidence in PostgreSQL. App roles cannot edit it. Protect database administration and keep independent [audit exports](./deploy/onprem/README.md#operations).

## Trust boundaries

- **Application code.** Users share the app process. PostgreSQL enforces the identity on the ticket it receives. A process handling concurrent requests can mix up their live tickets or redistribute data it has already received. Keep tickets in request-local state and use protected reads for records the app should never receive.
- **Assistants and agents.** A personal grant identifies the authorization used. Core cannot verify who typed a prompt or what an external assistant does with a result. A shared agent may retain data across calls. Only delegations requested through Core have a verified chain. Keep unrelated tools, persistent memory and independent credentials out of shared services.
- **Network access.** Network policies restrict pod connections. A named transfer records its approved fields. Browser traffic, separately authorized integrations and a recipient’s subsequent use of data require their own controls.
- **Audit coverage.** Ordinary ORM queries leave request and binding evidence. They do not produce a list of every row read. Use protected reads for that requirement. A failed statement inside an app transaction may appear only as a request failure.
- **Operations.** Tenant administrators, the identity provider, database operators and cluster controls are trusted. Code running inside Core inherits that trust. Keep third-party apps and agents in isolated workloads. Local Compose uses native accounts and skips independent deployment review.
- **External services.** Databases and services outside Goverun need their own access controls and audit logs.

[Deploy your app](./README.md#deploy-your-app) · [Connect your ORM](./README.md#connect-your-orm) · [Install a tenant](./deploy/onprem/README.md#install-a-tenant)
