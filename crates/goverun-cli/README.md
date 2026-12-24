# Native Goverun CLI

This crate builds the native `goverun` executable. The migration is in progress. The published package still has its original entry point. The help text includes commands that are being ported.

## Developer checks

From the repository root, use a recent stable Rust compiler, the platform's C toolchain for dependencies and Git.

```sh
cargo build --locked -p goverun-cli
cargo test --locked -p goverun-cli
cargo clippy --locked -p goverun-cli --all-targets -- -D warnings
cargo fmt -p goverun-cli --check
```

The tests use temporary profiles, local HTTP listeners, isolated Git repositories and a simulated Docker client. They do not need a developer session. Keep `GOVERUN_HOME` outside the project directory. When exercising Docker fixtures, set it to a new temporary directory and use a project name beginning with `gvrtest`. A profile containing organization settings is rejected for fixture views.

The [native workflow](../../.github/workflows/native-cli.yml) runs the tests on macOS, Linux and Windows for ARM64 and x86-64. The installer tests use local bytes in place of the network response. They check a first installation, an upgrade, and preservation of the prior executable on checksum and version errors. They do not publish anything.

```sh
sh tests/distribution/native-install.sh target/debug/goverun
```

On Windows run the equivalent test in a disposable PowerShell process. It also checks refusal of shared files and directory junctions in a temporary profile.

```powershell
powershell.exe -NoProfile -File tests/distribution/native-install.ps1 -Binary target/debug/goverun.exe
```

## Behavioral coverage

| Area | Verification and limits |
| --- | --- |
| Project links and Git | [Project tests](tests/project.rs) cover origin and name validation, private links, committed file hashing and a dirty tree. |
| Company deployment | [Remote tests](tests/remote.rs) cover noninteractive Git and image deployment, plan confirmation, imports, actions, identities, audit pagination and private sign-in links. Interactive recovery still needs verification. |
| PostgreSQL | [Catalog test](../../tests/distribution/catalog.sh) exercises an isolated server, inspection, a saved source, policy drafting and samples. It requires local PostgreSQL tools. |
| Accounts | [Account tests](tests/accounts.rs) exercise existing sessions, script input, permissions, a simulated OIDC provider, passkey callbacks and cancellation. The browser and authenticator still need end-to-end testing against Core. |
| Approvals | [Account tests](tests/accounts.rs) preserve decimal and bigint tokens, check the review hash and reject changed selections. The MCP integration suites cover independent decisions and tenant revocations. |
| Application views | [View tests](tests/views.rs) cover filters, permissions, scoped evidence, log overlap, private Docker queries and refusal of invalid responses. |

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

## Remaining migration work

- Finish the local lifecycle, templates, startup checks, trials, interactive onboarding and deployment recovery.
- Replace CLI-side container helpers, operator and restoration scripts, and the skill's verification utility. Keep third-party application runtimes separate from Goverun.
- Finish replacing the legacy distribution tests, run the complete browser and platform matrix, and compare the results with the shipping CLI.
- Package release images and native resources, verify the release artifacts and installers, and update the public documentation when the distribution is available.
