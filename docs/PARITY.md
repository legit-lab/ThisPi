# Parity evidence

TypeScript Pi defines user-visible behavior. Check session and settings compatibility, CLI/RPC field names, and reproducible outputs against the exact upstream source revision. Keep intended differences in the existing [allowlist](parity/allowlist.json) and confirmed open issues in the [gap ledger](parity/GAPS.md).

## 2026-12-10 inventory

`cargo xtask parity` inspected `b0e1f39b2432373757e0231e5e1d26ad30cf2227` against the Rust base. It reported 923 unallowlisted findings, including 879 commit entries, and 101 stale allowlist entries. The rerun reported 922 after allowlisting the documented `--fast` flag. The model catalog comparison was skipped because generated upstream data was absent. Behavioral coverage requires source inspection or differential results.

| Classification | Evidence |
| --- | --- |
| Missing | TypeScript Pi's `--agent-dir` is applied before startup, including the resume command. The Rust CLI has `PI_CODING_AGENT_DIR` but lacks the built-in flag. Candidate port [dd71a6fc76375aefcf3e837d334677acc4145c8d](https://github.com/earendil-works/pi/commit/dd71a6fc76375aefcf3e837d334677acc4145c8d). |
| Partial | Existing JavaScript extension compatibility covers a broad API surface. The gap ledger records Node features and SDK exports that need specific verification or throw unsupported errors. |
| Partial | The scanner flags `extensionChangelogVersions` as missing. The Rust settings SDK exposes the key and its getters and setters. Upstream also consumes it during interactive startup to handle extension changelogs. The scanner compares the typed settings struct and misses SDK-only support. |
| Not applicable | The inherited `--fast` flag is a documented Rust-only addition. |
| Needs investigation | Scanner differences in settings and extension exports, commit markers without behavior comparisons, and stale allowlist entries. |

## Phase 2 release comparison

The comparison target is Pi **v1.9.0** at `1a6ac0bd5f435e21e35f1f9314ac24765664820d`. The inherited contiguous sync remains `531340f100c6b682a602657b699a0ac27d522c30`. Rust has selectively ported behavior beyond that anchor. See [upstream provenance](UPSTREAM_SYNC.md).

| Primary classification | v1.9.0 | Observed `main` at `2d39829e4` |
| --- | ---: | ---: |
| Runtime features | 152 | 152 |
| API changes | 13 | 14 |
| Provider changes | 12 | 12 |
| Model catalog | 22 | 22 |
| Tool changes | 16 | 20 |
| Extension changes | 43 | 44 |
| Session changes | 12 | 12 |
| Bug fixes | 679 | 683 |
| Documentation | 354 | 361 |
| Tests | 159 | 159 |
| Refactoring / maintenance | 27 | 28 |
| **Unique non-merge package commits** | **1,489** | **1,507** |

The [inventory script](../scripts/parity-inventory.py) assigns one primary category per full commit SHA, records secondary areas from changed paths, identifies explicit reverts, and annotates Git port markers and allowlist entries. Run `python scripts/parity-inventory.py <upstream-checkout> v1.9.0 inventory.tsv` to reproduce it. There are 47 release-range port markers and 91 matching allowlist entries, including quiet commits. Subjects and paths route reviews to the right modules. Behavioral conclusions still require source or fixture evidence. Review paired reversions together, including the reverted default for transcript notices and the reverted change to temperature support.

The release scanner produced 913 unallowlisted entries without model data and 971 with the catalog from `@earendil-works/pi-ai@1.9.0` under local Node 26. The same release scan on CI's Node 22 line (v22.24.0) produced **970**. Its Node built-in section had no unallowlisted differences. The `ffi` row seen under Node 26 is outside the Node 22 baseline. The package SHA-1 is `72a580689e43a88fb704b8abe8cecb524e179bdd` and its SHA-512 matches the published integrity metadata. The catalog was generated at `2026-12-09T20:50:41.618Z`. It contains 44 providers and 1,893 models. The Rust bundled catalog has 42 providers and 1,757 models. The 58 catalog entries are provider-grouped comparison rows. They include the missing `google-ai-ultra` configuration. Account-specific and live catalogs need separate evidence.

### Prioritized migration tasks

| Priority | Finding | Next verification |
| --- | --- | --- |
| 1 | **Missing CLI behavior.** `dd71a6fc7` adds `--agent-dir` and persists it in the resume command. The v1.9.0 TypeScript parser ran locally and confirmed that the last value wins and that `--` ends option parsing. The Windows Rust CLI returned `Unknown option: --agent-dir` and left the requested directory absent. | Exercise CLI/environment precedence, invalid input, startup discovery and resume output with temporary directories. |
| 1 | **Missing assistant-level Bedrock retry.** `84975815b` matches a `Throttling error:` prefix. Rust already retries eligible transport responses and has a fixture for a throttling exception after streaming starts. Its shared assistant retry classifier lacks the prefix. | Replay the same before-stream and in-stream throttling responses in a loopback fixture. Preserve cancellation, retry limits and transcript output. |
| 2 | **Partial extension changelogs.** Rust has `extensionChangelogVersions` SDK getters and setters. The interactive package changelog flow from `b4b72a351` is a separate surface. | Compare first load, update, and restart with a local package and two changelog versions. |
| 2 | **Missing custom self-update configuration.** `8bc94b19f` exposes `PI_SELF_UPDATE_COMMAND` and `selfUpdateCommand`. Rust implements its own release installer. | Decide which installation paths should support a custom updater. Assert argument handling, exit status and config scope with a local command fixture. |
| 2 | **Catalog drift.** The published v1.9.0 snapshot exposes provider and model differences. | Reconcile IDs, request codecs and auth support before regenerating the Rust catalog. Preserve the Rust-only overlay. |
| 3 | **Session and tool review.** Candidates include `12a7ca7ee` tree summaries, `e73029b8e` compaction accounting, and the structured tool-argument cases in the existing ledger. | Compare the relevant session entry stream or tool output before assigning a port. The built-in tool name scan showed zero differences. |

The inherited gap ledger listed `842c73170` as open. Rust commit `13404a40` already ports Bedrock preferred strict-tool fallback and includes local stream fixtures. The later throttling retry above remains separate.

The pinned v1.9.0 model catalog generated 1,893 entries from 44 providers, compared with 1,757 entries in the current Rust bundle. The preview contains four Google Interactions chat entries, twenty OpenRouter chat-image entries, seven Pi Decision classifiers and eight Pi Image entries whose API IDs lack native registration. The Google AI Ultra provider also requires its OAuth flow. The catalog preview was kept separate from the shipped models while those transports are open.

### Native core follow-up

ThisPi now carries the startup profile override from `dd71a6fc7`, Bedrock retry classification from `84975815b` and custom update argv from `8bc94b19f`. The original finding rows above describe the compared Rust base. Custom updates resolve a Rust release and substitute the Rust crate name. ThisPi's own release repository remains open. [Verification](STATUS.md#2026-12-11-native-core-parity)

The refreshed v1.9.0 bundle contains 1,889 upstream entries from 43 providers. It includes the native OpenRouter image endpoints, Pi Image and Pi Decision. The Google Interactions transport passed local loopback tests. The four Google AI Ultra subscription entries remain outside the bundle pending a ThisPi OAuth registration in the Google pilot. [Open gaps](parity/GAPS.md#native-model-catalog-follow-up)

The local working tree implements startup package changelogs from `b4b72a351` for loaded Native plugins. It also includes the selected-prompt summary from `12a7ca7ee`, context-budget handling for `!!` from `e73029b8e`, and prompt and tree navigation coordination from `8a3e163b0`. The contiguous sync pin still points to `531340f10`. [Windows verification](STATUS.md#2026-12-11-thispi-and-native-parity)

## Regression comparisons

Use the same local fixtures in TypeScript and Rust. Cover agent ordering and tool batches, provider request payloads and stream endings, session load and compaction, RPC events, extension lifecycle, config precedence and migration, errors, and cancellation. Use faux providers or loopback mocks. Capture the upstream SHA, Rust revision, platform, exact command, and outcome. Record a behavior as Complete when the relevant junctions and output agree, or record the intentional difference with its reason.

## Phase 4 Native profile

The TypeScript reference remains v1.9.0 at `1a6ac0bd5f435e21e35f1f9314ac24765664820d`. The contiguous sync pin is unchanged. Core behavior follows upstream `packages/coding-agent/src/core/extensions/runner.ts`, the resource loader, and the existing Rust session and model runtime. The native wire contract has an independent reference in yannelli/pi-rust v0.12.45 and `pi-ext-sdk` v0.5.28.

| Surface | Evidence or difference |
| --- | --- |
| Core agent, providers, settings and JSONL sessions | Use the shared Rust implementation. Existing upstream parity findings remain tracked in the ledger. |
| Native Swarm | ThisPi adds explicit `/swarm` activation, named workers in separate conversations within the current process, and a shared board with mentions and channels. [Behavior](EXTENSIONS.md#native-swarm) |
| Native extension contracts | Both hosts consume protocol v1. The Rust host has framing, hook result and SDK executable tests. Exhaustive differential coverage of dialogs, providers, transformers, boundary drafts, event ordering and reload is open. |
| Code Mode | JSON plans replace arbitrary JavaScript. They support tool discovery, sequential calls, prior result references and durable replay. JavaScript control flow and text snippets require Compatibility. |
| Official examples | `dynamic-tools` ports session-start and slash-command tool registration from the pinned example, with local conflict and output tests. Other upstream examples need source review and dedicated fixtures. |
| Legacy API | Native implements named protocol methods and a small allowlist for legacy `pi.call`. Arbitrary TypeScript factories, closures, SDK child sessions and transported JS Chord facets require Compatibility. |
| ACP distributions | Native uses available binary, `uvx` or local distributions. Built-in and registry `npx` launchers require Compatibility. |
| Cancellation | Native sends JSON-RPC cancellation and promptly releases the caller. Compatibility allows a cancelled tool up to five seconds to reply. |
| Native package permissions | Plugin environment and credential exposure are stricter in Native. Packages that need privileged methods should declare managed permissions and distribute signed executable metadata. |
| Project trust on reload | Both builds recheck saved trust and the global policy when the project started without protected resources. Reload does not save implicit trust for new project resources. |
