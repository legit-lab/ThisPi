# ThisPi decisions

## 2026-12-10

- Base ongoing development on yannelli/pi-rust v0.12.45. Use the TypeScript repository and commit in the existing parity configuration as the behavioral reference. Retain the codebase and the `pi` command, settings paths, and session formats.
- Keep the existing native stdio JSON-RPC protocol, external Rust SDK, and signed marketplace. Use bigfish1913's SDK documentation and runnable stub as references. Require compatibility evidence before changing the extension contract.
- Keep QuickJS as the default Compatibility engine, with the inherited Node options. Introduce Native as an optional profile after preserving protocol behavior and tracing all JavaScript dependencies.
- Use project Markdown agents and skills with model inheritance. The main agent owns file assignment, reviews, Git, and external operations.
- Use ohmyrust v0.5.0 as a development-only quality tool. The project file aligns its checks with existing workspace commands. The init preview also proposed generic Clippy, deny, and task-runner templates. Review those separately against the inherited lint and dependency policies. The gate adds a literal `.ohmyrust/` ignore rule. Keep the project configuration visible to Git and ignore local receipts.
- Use the existing parity workflow and ledger as the starting point. Record observed upstream revisions independently of the verified sync pin. Preserve the exact commit-marker convention.
- Give the Codex proxy fixture a scoped `NO_PROXY` default so its loopback assertions are independent of the developer machine. Keep the explicit bypass case in the same test suite.
- Compare Windows working directories in the durable live-settings example through the native path returned by `cygpath`. A temporary directory can have several valid Git Bash mount paths.

## Phase 2 stabilization

- Compare the fixed v1.9.0 tag and its published catalog. Use the moving `main` snapshot for discovery and preserve the inherited contiguous sync pin until behavior is reconciled.
- Remove the unused direct `reqwest` edge from `pi-agent`. Match the `md5` crate import in `pi-js`'s manifest. Give `pi-evals` one dependency-specific scanner exception for its TUI oracle outside the regular source tree. Preserve all audit findings while their disposition is documented.
- Upgrade the locked P-521 signing stack for `RUSTSEC-2026-0662` in one three-package patch batch. Assess shared JSON and URL patches independently and keep major archive and SQLite updates in separate changes.
- Use focused Rust verification and a pinned per-finding audit baseline during development. Keep full workspace checks for significant integration changes and require parity and cross-platform CI for releases. Use one Cargo target per checkout with compact development and test profiles and no incremental compilation by default.
- Use the upstream `pi-ext-sdk` v0.5.28 revision and preserve stdio JSON-RPC v1. Keep the scaffold and first-party examples in a standalone Cargo workspace. This keeps the SDK dependency outside the application build graph.
- Extend `package.json` with `pi.plugin` for managed Rust distributions. Use the current package settings and extension filters. Local installation confirms trust with `--trust`, scopes host permissions, and binds the entry point to the executable's SHA-256. Content-based paths let Windows update a plugin while a previous version is running.
- Extend the existing signed marketplace with explicit community signing keys and keep the official key available for mirrors. Bind community updates to the installed signer. Schema-1 marketplace entries retain their legacy execution contract. See [Marketplace](PLUGIN_MARKETPLACE.md) and [Extension security](EXTENSION_SECURITY.md).
- Extend the native protocol fixtures to observe the shutdown reply, exit notification and process exit. Use the independently released Rust SDK and the signed marketplace package as separate Windows compatibility evidence.
- Keep validation in the existing Windows, Linux and macOS CI matrix. Use a read-only token and disable checkout credential persistence. Hosted results remain pending.

## Phase 4 runtime profiles

- The release build selects `--no-default-features --features native`. Keep Compatibility the workspace development default so the full inherited test suite still runs. Reject combinations that could label a Compatibility binary as Native.
- Keep the registry and session integration shared across the Rust protocol host and the Compatibility host. Use protocol v1 and the existing SDK. Native Code Mode accepts bounded JSON plans with sequential calls, explicit result references and durable replay. Existing JavaScript snippets run in Compatibility.
- Native accepts executable formats used by the host platform. It starts children with an environment allowlist, checks managed host permissions and requires explicit credential permission for sensitive APIs. Apply signed managed executable metadata at installation and launch. Recheck deferred project trust before resolving packages on reload.
- Keep Markdown skills, prompt templates, themes, settings and session data compatible. Native JavaScript/TypeScript plugin code is migrated explicitly, starting with the upstream dynamic-tools example. [Migration guide](LEGACY_EXTENSION_MIGRATION.md)

## Official Rust extensions

- Use the existing signed registry, preserving the upstream release tag and archive verification. Install the Rust SDK Hello World example and official Todo first. Keep the manifest distinction and record compatibility per workflow. [Collection audit](EXTENSIONS.md#official-rust-collection)
- Let the Native host set `PI_CODING_AGENT_DIR` to the active profile for child SDK startup. Keep the inherited environment allowlist and the existing host permissions.
- Use the default Pi directory for the Windows launchers. Add the signed `subagents` and `web-search` packages for delegation, search and URL retrieval. Install the Native CLI in the existing user PATH directory and configure `piBin` to the installed executable so Windows child agents use the same CLI. [Verification](STATUS.md#2026-12-11-windows-global-native-cli)

## Native core parity

- Compare the built-in CLI, session and provider behavior with the pinned TypeScript release. Third-party JavaScript extensions are outside the Native parity target. Keep the Rust extension system for new extensions. [Parity evidence](PARITY.md)
- Apply `--agent-dir` before dispatch and carry the selected profile in child process environments and resume commands. Read custom updater arguments from the user's environment or global settings. Resolve the update from the Rust release source and use the Rust crate name for the package placeholder. [CLI](../crates/pi-coding-agent/docs/cli.md) · [Settings](../crates/pi-coding-agent/docs/settings.md)

## Product name

- Use ThisPi in the terminal banner and project documentation. Keep the `pi` command, `.pi` paths, published plugin protocol and persisted tool names compatible.
- Use the v1.9.0 model catalog data and retain the local model overlay. Keep the Google AI Ultra subscription entries out of the bundle until ThisPi has an eligible OAuth registration.
- Read `THISPI_RELEASE_REPO` from the runtime or build environment for release checks and self-update. Treat an unconfigured build as local. Catalog overlays, telemetry, report uploads, account sharing, and remote marketplace lookup each require their corresponding explicit endpoint. Keep the pinned SDK and the cached signed packages usable as compatibility dependencies.

## Native delegation

- Keep upstream `/compact` unchanged for parity and ship `builtin:compactv2` (`/compactv2`) as an opt-in Native built-in extension implementing OpenCode v2's prompt-cache-preserving single-call compaction, `low` default summary thinking, single template nudge, progressive oldest-first overflow flattening, background precomputation, and `compactV2` settings (with `/compactv2 auto on|off` to replace native auto-compaction).
- Enable Swarm for the current conversation through `/swarm <task>`. Register its four tools on activation and remove them on `/swarm stop`. Reuse independent Rust sessions, respect the coordinator’s active built-in tools and policy, and deliver board messages to idle workers through mentions.
- Keep the shared board and roster beside saved sessions. Use ThisPi’s terminal panel for the board and live worker inspection. Adapt role prompts to the available tools and preserve worker files through Git’s clean worktree removal.
- Suppress the legacy `marketplace:subagents` executable on Native startup. Keep cached packages for Compatibility.
- Load Native executable extensions concurrently in `NativeHost::load` while preserving deterministic registration order.

## Fullscreen workspace panel

Native uses an optional right panel in fullscreen featuring the ThisPi logo and version, workspace, Git branch, model, agent status, Todo list, and Swarm. The Swarm view opens a shared board, a structured Overview (`view.json`), and live tool activity for individual workers, with built-in zero-token stall monitoring, narrator overview updates, and per-model quota exhaustion tracking. Resolve cached marketplace Todo and Subagents to the built-in behavior on Native startup.

For missing search configuration from the cached Web Search package, the host implements OpenAI Responses web search using the active model and its configured endpoint. Preserve the package’s direct key path and keep credentials in the host.
