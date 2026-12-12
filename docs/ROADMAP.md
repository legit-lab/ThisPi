# ThisPi roadmap

| Phase | Work | Completion evidence |
| --- | --- | --- |
| 1. Audit and baseline | Inventory the inherited workspace, document security and parity gaps, and run Windows checks first. | [Status](STATUS.md) records actual outputs and blockers. Linux and macOS report separately. |
| 2. Stabilization and upstream reconciliation | Maintain the ThisPi identity and OpenCode setup. Triage the gate, reconcile a pinned TypeScript release, validate native extension contracts, and prepare the platform matrix. | Record strict gate findings, a prioritized release inventory, actual Windows extension results, and the Native profile's build blockers. |
| 3. Native extension SDK and marketplace | Scaffold, test, package and install Rust plugins with protocol v1. Extend the existing marketplace for trusted community registries. | Record Windows results in [Status](STATUS.md). Linux and macOS need the same managed plugin workflow and fixture checks. |
| 4. Runtime profiles | Ship the Rust protocol host, JSON-plan Code Mode, and Native build graph. Retain the Compatibility source and upstream oracles during migration. | Build and inspect the Native CLI across platforms, run SDK fixtures in both profiles, and track protocol and export differences. |
| 5. Upstream parity | Extend the daily report with release detection and source-reviewed migration tasks. Prepare local branches and draft PR material for verified ports. | The report records exact revisions, behavior classifications, and differential evidence. Remote PR creation needs an authorized destination and review. |
| 6. Native ecosystem | Use the existing signed marketplace for the official Rust collection. Configure the default Windows profile with Todo, Subagents, Web Search and the Hello World example. | Verify delegation, web tools, Todo and shutdown on Windows. Validate the remaining priority extensions by workflow and record host or platform gaps before expanding the installed selection. [Extension compatibility](EXTENSIONS.md#official-rust-collection) |
| 7. Performance, security, and platforms | Set reproducible baselines, review trust and package verification, and run Windows, Linux, and macOS checks. | Record environment and raw measurements for startup, memory, session loading, large context, streaming latency, tools, plugins, JSON-RPC, concurrent agents, and build times. Review regressions against measured baselines. |
| 8. Release preparation | Prepare install artifacts, provenance, migration notes, and verified release instructions. Replace the inherited publish-on-main-CI path with an explicit publication approval. | Approval precedes publication. |

Current results and outstanding checks are in [Status](STATUS.md). Each change should cover one behavior or tooling improvement with a reviewable diff.

The [release comparison](PARITY.md#phase-2-release-comparison) orders small migration tasks. Hosted Linux and macOS results, broader Native protocol differential coverage, and scoped work on inherited RustSec and static audit findings remain open. See [security findings](SECURITY.md#phase-2-dependency-advisories) and [runtime boundaries](ARCHITECTURE.md#javascript-runtime-boundaries).

Use focused checks and one compact Cargo target for development. Protect the inherited static audit baseline in CI and reduce it through scoped fixes. Keep the remaining ZIP and zstd advisories tracked against the features and APIs that ship. Release candidates require the pinned parity checks and green CI on all three platforms. See [build hygiene](BUILD_HYGIENE.md).
