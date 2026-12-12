# Security and trust

Use the [base security policy](../SECURITY.md) for inherited issues in yannelli/pi-rust. A ThisPi-specific advisory channel and supported-release policy are part of release preparation.

## Inherited controls

- Project trust gates relevant project configuration and extension operations. Review project and user scopes before touching loaders, MCP startup, or package installation. See [settings](../crates/pi-coding-agent/docs/settings.md) and [marketplace](../crates/pi-coding-agent/docs/marketplace.md).
- Marketplace install verifies the Ed25519 signature over the index bytes, protocol and platform requirements, and the archive SHA-256 and size before extraction. Release installers verify their release archive checksum. The base release workflow also generates artifact attestations. See [install verification](../crates/pi-coding-agent/docs/install.md#verify-the-build-provenance).
- Marketplace cache reuse checks the regular executable against a locally recorded digest. The agent directory remains local trusted storage. Managed `pi.plugin` packages additionally recheck the manifest's executable digest before launch. [Extension security](EXTENSION_SECURITY.md) · [Marketplace installer](../crates/pi-coding-agent/src/packages/marketplace_install.rs)
- Native extensions run as child processes. The process boundary limits accidental in-process failures. An executable still runs under the user's OS identity. Review inherited environment, filesystem and network access, and cancellation and cleanup paths before expanding host capabilities. See [native lifecycle](extensions/native-protocol.md#lifecycle).
- Model auth and extension hooks can handle credentials. Use sanitized logs and fixtures with faux providers, local HTTP servers, and temporary agent directories. Keep keys out of documents, parity reports, and fixtures.

## Open checks

Test package verification failure and rollback, cross-platform process cleanup, and credential redaction. Review inherited dependency advisories and licensing with available tools. Keep approval for release publishing and remote writes explicit.

Phase 2 confirmed the local package trust boundary and two inherited cleanup and lifetime concerns. The SQLite transaction callback can be dropped after `BEGIN IMMEDIATE`, before rollback and handle invalidation. A focused cancellation regression should precede a cleanup change. The QuickJS SQLite cursor manufactures a `'static` statement lifetime and relies on ordered destruction. Source review found the expected drop order on the inspected paths. The finding remains open for a scoped ownership review. [Transaction](../crates/pi-durable/src/storage/sqlite/connection.rs) · [Cursor](../crates/pi-js/src/node/sqlite_iter.rs)

## Phase 2 dependency advisories

The checksum-verified `cargo-audit` v0.23.0 scanned `Cargo.lock` with RustSec database `b6bd079d7ce4e1ea314929f0f34728f9a4bef488` and initially exited 1 with 16 matches. `pi-js` uses the affected P-521 prehash signing API. The update to `p521 0.14.1` also resolved `ecdsa 0.17.1` and `elliptic-curve 0.14.3`. The rescan found 15 matches and cleared `RUSTSEC-2026-0662`. [RustSec database](https://github.com/RustSec/advisory-db/tree/b6bd079d7ce4e1ea314929f0f34728f9a4bef488)

### Build hygiene follow-up

Phase 3 keeps the nine outstanding ZIP and zstd advisories visible. The marketplace now limits downloads and extracted contents. ZIP parsing still uses the locked reader. See [extension security](EXTENSION_SECURITY.md).

Reviewed all 15 matches against the resolved dependency graph, enabled features and call sites. The same database now reports **nine** matches. No advisory exclusions were added. Severity is the published CVSS score where the advisory provides one. Reachability describes ThisPi's inspected build and call paths.

| Advisory and prior version | Severity | Dependency and reachability | First fix and outcome |
| --- | --- | --- | --- |
| `RUSTSEC-2026-0649` · `serde_json 1.0.154` | Unscored | Direct across the workspace, also through Reqwest and Oxc. The `raw_value` feature is absent from the inspected feature graph and workspace code has no `RawValue` consumer. | `1.0.157`, locked. Patch also addresses `0650`. |
| `RUSTSEC-2026-0650` · `serde_json 1.0.154` | Unscored, prioritized denial of service | Provider, MCP and RPC paths deserialize untrusted input to `Value`. | `1.0.157`, locked. Check JSON, protocol and session compatibility. |
| `RUSTSEC-2026-0659` · `serde_json 1.0.154` | Unscored, undefined behavior when reached | Requires deserializing directly into a map with `bool` keys. No such workspace consumer found. | `1.0.156`, covered by `1.0.157`. |
| `RUSTSEC-2026-0592` · `url 2.5.8` | Unscored, prioritized denial of service | Direct in `pi-js`, `pi-mcp`, `pi-coding-agent`, `pi-durable` and `pi-env`, also via Reqwest and Tower HTTP. Extension URL getters, OAuth handling and doctor call `origin()` directly or through `url::quirks`. | `2.5.9`, locked with `form_urlencoded 1.2.3`. Changed origins for unsupported inner `blob:` schemes are an intentional standards correction. |
| `RUSTSEC-2026-0620` · `curve25519-dalek 5.0.0` | Unscored, crypto correctness | Transitive through `pi-js` → `x25519-dalek`. The affected AVX-512 backend requires opt-in compiler features and the vulnerable primitives use Edwards or Ristretto points. The workspace config and host build do not opt in. | `5.1.0`, locked. Verify key exchange and Node compatibility. |
| `RUSTSEC-2026-0459` · `libsqlite3-sys 0.38.2` | 6.8 medium | `pi-durable` and `pi-js` use bundled SQLite through `rusqlite`. Exposure requires opening a database and adjacent WAL supplied by a less-trusted party. `node:sqlite` accepts database paths and can reach the bundled reader. | `0.39.0` via `rusqlite 0.41`. Locked `0.39.1` and `rusqlite 0.41.1`. Adapted iterator APIs for column metadata. This upgrade declares Rust 1.89 and updates bundled SQLite behavior. |
| `RUSTSEC-2026-0344` · `ruzstd 0.8.2` | 7.5 high | Direct in `pi-ai`. Production compresses outbound Codex requests. The affected decoder is used in tests to inspect locally generated requests. | `0.9.1` open. This `0.x` minor upgrade declares Rust 1.87 and needs encoder and wire-format round-trip verification. |
| `RUSTSEC-2026-0367` · `zip 7.2.0` | 7.3 high | Direct in `pi-coding-agent`. Manual extraction masks Unix permissions to `0o755` or sets `0o755` on the ACP executable. | `9.0.0` open. |
| `RUSTSEC-2026-0368` · `zip 7.2.0` | Unscored | The affected `ZipArchive::extract` API is unused. Manual package and ACP readers skip symlinks. | `9.0.0` open. |
| `RUSTSEC-2026-0369` · `zip 7.2.0` | 9.1 critical | Neither convenience extract API is called. The manual readers skip symlinks before writing files. | `9.0.0` open. |
| `RUSTSEC-2026-0429` · `zip 7.2.0` | 7.5 high | The vulnerable symlink allocation is in `ZipArchive::extract`. Manual readers skip symlink entries. | `9.0.0` open. |
| `RUSTSEC-2026-0545` · `zip 7.2.0` | 6.5 medium | `aes-crypto` is disabled and the readers do not pass passwords. | `9.0.0` open. |
| `RUSTSEC-2026-0546` · `zip 7.2.0` | 7.4 high | The affected convenience extract APIs are unused. Manual readers skip symlinks and check enclosed relative paths. | `9.0.0` open. |
| `RUSTSEC-2026-0547` · `zip 7.2.0` | 7.5 high | The legacy Shrink, Reduce and Implode decoders require `legacy-zip`, which is disabled. | `9.0.0` open. |
| `RUSTSEC-2026-0548` · `zip 7.2.0` | Unscored | All inspected ZIP call sites read central-directory entries using `ZipArchive`. No `ZipStreamReader` or local-header stream extraction. | `9.0.5` open. The upstream header-consistency check is opt-in. |

The ZIP feature graph enables `deflate-flate2` with defaults disabled. This applies to signed marketplace archives, URL packages and the ACP installer. The marketplace verifies its archives before extraction. ZIP `9.0.5` declares Rust 1.88. Review the major upgrade separately with the same feature set and Windows and Unix fixtures covering regular files, paths, permissions and rollback. [Package reader](../crates/pi-coding-agent/src/packages/archive.rs) · [ACP reader](../crates/pi-coding-agent/src/acp_client/install.rs)

Unmaintained packages are `bincode 1.3.3` and `unsafe-libyaml 0.2.11`. The refreshed registry index flags `clipboard-win 5.4.1`, `pin-project-lite 0.2.17`, `serde 1.0.229`, `serde_core 1.0.229` and `serde_derive 1.0.229` as yanked. Track those separately from vulnerability matches.
