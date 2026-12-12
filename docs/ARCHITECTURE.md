# Architecture and bootstrap audit

The starting point is [yannelli/pi-rust v0.12.45](https://github.com/yannelli/pi-rust/tree/3aa7d671d7108d5e1934352004bf19f96a73e740). The workspace has 19 members, a shared lockfile and lints, and a local `rquickjs-sys` patch. Shared dependencies cover async I/O, serialization, HTTP and TLS, and schema support. See [Cargo.toml](../Cargo.toml).

| Area | Inherited implementation |
| --- | --- |
| Agent and providers | `pi-agent` owns the turn loop, tool hooks, validation, nested execution, and cancellation. `pi-ai` owns provider adapters, streaming, auth, and the generated model registry. |
| CLI and context | `pi-coding-agent` owns `pi`, interactive, print, JSON, RPC, and ACP entry points, built-in tools, context and resource discovery, settings, JSONL sessions, branching, and compaction. `pi-tui` owns terminal input and rendering. |
| Integrations | `pi-mcp` provides MCP transports and lifecycle support. The CLI hosts ACP and connects to ACP providers through `acp`, `acp_client`, and `pi-ai`. `pi-codemode` runs scripted tool orchestration. |
| Extension runtime | Native starts executables through the Rust JSON-RPC host. Compatibility retains `pi-js`, patched QuickJS, TypeScript transpilation, Node-compatible modules and the optional external Node backend. |
| Sessions beyond the CLI | `pi-durable`, `pi-chord`, `pi-env`, and `pi-env-daemon` provide durable tasks, runtime facets, and environment services. `pi-embedded` exposes embedding interfaces. `pi-client`, `pi-protocol`, and `pi-server` support the retained experimental server stack. |
| Shared and verification code | `pi-schema` and `pi-telemetry` provide validation and instrumentation. `pi-evals` holds evaluation scenarios. `xtask` generates parity and release reports. Crate tests, integration fixtures, and scripts underpin the three-platform CI workflow. |

## Native extensions

Protocol v1 covers initialization and capabilities, tools, commands, providers and virtual models, events and hooks, MCP calls, logging, cancellation, and shutdown. `pi-ext-sdk` in `yannelli/pi-rust-extensions` exposes async handlers and a host handle. The ecosystem already contains background-task, hook, and subagent extensions and a signed marketplace. Bootstrap inspected SDK snapshot `a56a57a1d2602a1af08861c754c00d8255d2041b` (v0.5.28); end-to-end coverage of those packages remains to be measured. See the [protocol](extensions/native-protocol.md), [SDK](https://github.com/yannelli/pi-rust-extensions/tree/a56a57a1d2602a1af08861c754c00d8255d2041b/crates/pi-ext-sdk), and [marketplace guide](../crates/pi-coding-agent/docs/marketplace.md).

The bigfish1913 fork at `8d9c1cd41b81302309048a1d5818779b77a75962` loads Rust dynamic libraries through an in-process C-compatible ABI. Its `rpi-plugin-sdk` uses an explicit version and vtable size, producer-owned frees, panic containment, and a plugin stub with host integration tests. The version and capability checks and the runnable stub are useful SDK design references. An in-process loader would introduce pointer ownership and unloading risks across the host boundary. ThisPi retains protocol v1 and its child process boundary. See the [ABI SDK](https://github.com/bigfish1913/pi-rust/tree/8d9c1cd41b81302309048a1d5818779b77a75962/crates/rpi-plugin-sdk) and [ABI design](https://github.com/bigfish1913/pi-rust/blob/8d9c1cd41b81302309048a1d5818779b77a75962/docs/promotion/12-plugin-abi-design.md).

Phase 3 uses the upstream SDK builder and in-memory test host directly. `packages/config_cmd.rs` and `PackageManager` manage discovery, settings and enablement. Marketplace v1 joins a verified release index with platform assets and local install state. Phase 4 moves the host side of the same stdio protocol to Rust. The host uses the existing tool registry, session hooks, model runtime, dialogs and MCP services. [Native host](../crates/pi-coding-agent/src/extensions/native_host.rs)

## Gaps and risks

- The Native host implements named protocol methods. Compatibility also exposes arbitrary JavaScript API calls and Chord facet scripts. See the [profile parity ledger](PARITY.md#phase-4-native-profile).
- QuickJS has documented Node and SDK behavior gaps, including extensions that require native Node add-ons, incomplete child session APIs, and UI differences. Compatibility fixtures cover these surfaces as migration work continues. [Existing gaps](parity/GAPS.md)
- The phase 1 scanner can find likely drift in names and commit history. It leaves rendering, provider requests, compaction, and other runtime behavior to source review and differential tests. See [Parity](PARITY.md).
- The strict Rust quality gate starts with inherited findings, including vendored bindings. Investigate focused first-party cases and verify fixes before applying waivers or altering tooling policy. See [Status](STATUS.md).
- The dependency scan flagged `pi-js`'s `md-5` and `pi-evals`'s `pi-tui`. Phase 2 uses the real `md5` library name as the Cargo dependency key and documents the scanner exception for the TUI oracle. The unused direct `pi-agent` dependency on `reqwest` was removed.
- The workspace manifest declares Rust 1.85. Locked Windows metadata shows that the Oxc dependencies require Rust 1.97. The source install guide now recommends the stable toolchain used by CI. The bootstrap used Rust 1.100.1.

## JavaScript runtime boundaries

Build the Native distribution with `cargo build --locked -p pi-coding-agent --bin pi --no-default-features --features native`. Plain workspace commands retain Compatibility as the development default during migration. Combining the two explicit features fails the build. `--extension-runtime native` exercises the Rust plugin host in a Compatibility binary. The process still contains the compiled Compatibility code in that build.

| Surface | Classification | Native behavior |
| --- | --- | --- |
| `pi-js`, vendored `rquickjs-sys` C build, Oxc, dynamic imports, virtual modules, SDK bundle, external Node worker | Compatibility runtime | Dependencies, embedded scripts and worker entry point are compiled only with `compatibility`. Native reports JavaScript or TypeScript entry points as unsupported. |
| `extensions/js/native*.js`, built-in JS SDK factories and UI and provider shims | Compatibility runtime | Rust starts and reaps executables and uses the same Rust application services. Built-in MCP, tool search and provider adapters are Rust. |
| `pi-codemode` sandbox and `pi-durable` integration | Compatibility runtime | CLI and durable use the same Rust runner for bounded JSON plans. Tool discovery, call authorization, cancellation and durable replay remain available. |
| Chord `js`, Oxc facet bundler, transported JavaScript presentation and session facets | Compatibility runtime | Rust facets and durable services remain. Build and loading errors explain the Compatibility requirement for legacy facet packages. |
| npm, pnpm and Bun package commands and install scripts | Compatibility runtime | Native installs local Rust packages and signed marketplace bundles. Git and URL packages can provide static resources or native binaries without dependency installation. Existing managed npm caches can still supply static resources. |
| ACP registry `npx` distributions | Compatibility runtime | Native uses ACP binary, `uvx` or local distributions when available. Saved `npx` entries from the registry or built-ins require Compatibility. Explicit external commands in user configuration use their own runtimes. |
| `nodejs-semver`, package manifests, Markdown/TS syntax support and Node-shaped I/O error text | Rust runtime data | Handles existing package versions, configuration, source text and error formats. These are Rust implementations. |
| `pi-ai/build.rs`, provider runtime and built-in model catalog | Rust runtime/build | Build reads bundled data. Node catalog generation under `scripts/` and the catalog workflow is development-only. |
| Browser export | Compatibility browser code | Native produces static HTML. Compatibility preserves upstream browser-script export. |
| `scripts/*.mjs`, upstream parity oracles, `xtask` and npm catalog generation | Development-only | Used to compare upstream behavior or regenerate data before build. The install scripts download or install a Rust binary. |
| `tests/fixtures/native/fixture.mjs`, Node 22 and JS-host integration tests | Test-only | Node 22 runs the old protocol fixture and serves as the Compatibility host when forced. Native has a separate executable SDK fixture. |
| JavaScript code in workspace or `Cargo.lock` with no edge to `pi` | Compatibility, development or test-only by owning package | Workspace and lockfile entries remain for those targets. No additional unused JavaScript engine was identified. |

The Phase 3 Node 22 result used the `extensions::native` filter and `PI_EXTENSION_RUNTIME=node`. It covers protocol behavior, with a Node fixture acting as the child for the legacy tests, and the SDK Hello test adds a real Rust child. `tests/extensions/harness.rs` asserts the host did not fall back to QuickJS. The result verifies the Compatibility bridge and the tested child contracts. [Fixture harness](../crates/pi-coding-agent/tests/extensions/harness.rs)
