# Build hygiene

## Verification by change

| Change | Local checks |
| --- | --- |
| Rust code or dependency patch | `cargo fmt --all -- --check`, `cargo clippy --locked -p <affected-crate> --all-targets -- -D warnings`, and `cargo test --locked -p <affected-crate> --lib <filter>`. Add the relevant integration target and downstream consumers for shared interfaces. |
| Significant integration change | Run `cargo test --workspace --locked --no-fail-fast` once after focused checks. Examples include changes to a shared runtime boundary, build graph or protocol that scoped tests cannot cover. Record the reason and results. |
| Documentation or workflow only | Check links, scripts and workflow syntax as applicable. Reuse existing Rust results for the same code and configuration. |
| Release candidate | Require successful Windows, Linux and macOS CI for the candidate source. Run `cargo test --locked -p xtask parity` and produce the full parity report against the pinned upstream checkout with its model catalog. Review the relevant behavioral fixtures and record the source and upstream revisions. See [parity](PARITY.md) and [releases](agents/release.md). |

Keep test commands locked. Tests use faux providers or loopback fixtures. Rerun a failing target with a scoped log that captures its assertions before deciding whether a broader rerun is useful.

## Static analysis

`python scripts/audit-baseline.py` uses ohmyrust v0.5.0 and reports the raw audit exit plus inherited, new and resolved counts. An added finding fails the check even when another finding disappears in the same change. `python scripts/audit-baseline.py --strict` fails on all findings. Use `ohmyrust audit --cwd . --json` for the full file and line inventory. Use the strict ohmyrust gate when a significant integration change warrants the full workspace suite.

The checked-in inventory is a multiset of SHA-256 fingerprints. Each location-based fingerprint includes the repository-relative path, rule, severity, scope, diagnostic and trimmed source line. Line shifts and checkout paths do not change it. File-wide clone-density and line-count diagnostics identify the file and rule without including their printed measurements. When findings are fixed, run `--prune` to remove those entries so that CI will catch a later reintroduction. Review tool upgrades and baseline migrations as separate changes. Linux CI runs the same comparison and rejects additions to the PR's parent baseline. The raw audit and tracked security findings remain visible.

## Cargo artifacts

Use one Cargo target directory for this checkout. The default is `target/`. If the drive is constrained, set `CARGO_TARGET_DIR` to a single dedicated path for the checkout across build, test and Clippy commands. Reuse that path and the default profile between commands. Avoid sharing it with unrelated checkouts or keeping a second target as a fallback.

Run CLI tests and builds of different extension profiles sequentially when they share a target directory. A test that launches `target/debug/pi` can start a different build after Cargo releases its build lock.

The dev and test profiles generate compact builds with incremental compilation off and share those settings with CI. For debugging, temporarily use `CARGO_PROFILE_DEV_DEBUG=line-tables-only` for build or `CARGO_PROFILE_TEST_DEBUG=line-tables-only` for tests. Changing the build profile, toolchain, dependency features or compiler flags can create additional copies. Use a small Cargo job limit on memory-constrained hosts. The workspace uses Cargo's native artifact cache locally and the existing hosted CI cache.

Keep test inputs and diagnostic logs outside disposable target trees. After inspecting the path and confirming no builds are active, use `cargo clean --target-dir <path>` for obsolete project outputs. Cargo registry downloads, the Cargo Git cache and Rustup toolchains are reusable across projects. Manage them separately from ThisPi cleanup. See [status](STATUS.md) for the measured Windows inventory and recovery.

The Windows inspection found separate hashed test binaries for earlier and updated dependency graphs in the same target. Cargo also reported multiple versions of several dependencies, including `syn`, `base64` and `windows-sys`. The native `cc` build dependencies serve bundled SQLite, Ring, QuickJS and zstd. Machete reported no unused workspace dependency. Keep feature and toolchain choices consistent to reuse artifacts without pruning dependencies by name.
