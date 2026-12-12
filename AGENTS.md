# Development Rules

- ThisPi maintains its own distribution. Start with [status](docs/STATUS.md) and the [roadmap](docs/ROADMAP.md). Keep the original TypeScript Pi as the behavioral reference.
- Kullanıcıyla her zaman Türkçe konuş.
- Rust-only port of the TypeScript pi harness. Keep JSON field names, session files, and config paths compatible with upstream pi.
- Tests must not use real provider APIs or keys: use `pi_ai::providers::faux` or a local mock HTTP server.
- Providers emit events only through `pi_ai::MessageBuilder`, and every stream must end with `Done` or `Error`.
- Keep comments short and only where the code cannot say it. No `unsafe` code.
- Regenerate `crates/pi-ai/models.json` from upstream catalog data instead of editing many entries by hand.
- Commit messages use Conventional Commits (`feat(scope): ...`, `fix: ...`, `feat!:` for breaking changes); the release workflow derives versions and CHANGELOG.md from them. Never edit versions or CHANGELOG.md by hand; use `cargo xtask`.
- Never commit unless asked.
- Build the distributable CLI with `cargo build --locked -p pi-coding-agent --bin pi --no-default-features --features native`. Check normal and build edges with `cargo tree`. Keep JavaScript engines and launchers in the explicit `compatibility` feature and run the Native SDK fixture before release.

# Lightweight verification

- For small Rust changes, check formatting, run only the relevant unit and integration tests, and run Clippy with `-D warnings` on affected crates only.
- Keep routine development checks focused. Run the full locked workspace suite only for major integration changes or releases. Full parity checks and cross-platform CI are release requirements.
- Repeat a test run only after a relevant change or for a specific diagnostic or verification reason. Benchmark only when the task needs a measurement. Full rebuilds are opt-in.
- Reuse the existing Cargo target directory. Never clean it automatically.
- Keep test output concise and record the exact commands and results. [Build hygiene](docs/BUILD_HYGIENE.md)

# Parity with upstream

- Upstream is `earendil-works/pi` on GitHub. [`docs/parity/upstream.json`](docs/parity/upstream.json) records the upstream commit this port has caught up to.
- When you port an upstream commit, write `upstream <sha>` with the 9-character SHA in the commit message, for example `fix(ai): recover from Copilot request-size overflow (upstream 73f8de80b)`. The parity report marks a commit as ported only on that exact text, so do not write `upstream <sha>` for a commit you did not port.
- Record accepted differences in [`docs/parity/allowlist.json`](docs/parity/allowlist.json) with a reason, and open gaps in [`docs/parity/GAPS.md`](docs/parity/GAPS.md). User-facing differences also go in the README section "Differences from upstream pi".
- `cargo xtask parity --upstream <checkout>` writes the gap report. The Parity workflow runs it daily and updates the issue labeled `parity-report`.

# Playbooks

| Task | Read |
| --- | --- |
| Find gaps, port upstream commits | [docs/parity/README.md](docs/parity/README.md) |
| Change edit diffs, patches, or word highlights | [docs/parity/jsdiff.md](docs/parity/jsdiff.md) |
| Close a Node API gap in the extension runtime | [docs/agents/node-compat.md](docs/agents/node-compat.md) |
| Diagnose a CI failure or a flaky test | [docs/agents/ci-triage.md](docs/agents/ci-triage.md) |
| Ship a change | [docs/agents/release.md](docs/agents/release.md) |
| Run the scheduled gap review | [docs/agents/daily-gap-check.md](docs/agents/daily-gap-check.md) |
| Change the Cursor or Google Antigravity provider | [docs/providers/subscription-providers.md](docs/providers/subscription-providers.md) |
| Change a `fancy-regex` markdown rule in pi-tui | [crates/pi-tui/docs/fancy-regex.md](crates/pi-tui/docs/fancy-regex.md) |
| Change Markdown code block detection or Mermaid streaming | [crates/pi-tui/docs/marked-code-blocks.md](crates/pi-tui/docs/marked-code-blocks.md) |
| Change UTF-8 validation in `pi-durable/src/env/utf8.rs` | [docs/agents/ci-triage.md](docs/agents/ci-triage.md#utf-8-kernel-assembly-check) |
| Change RSA in `node:crypto` | [crates/pi-js/docs/rsa.md](crates/pi-js/docs/rsa.md) |

All documents are listed in [docs/INDEX.md](docs/INDEX.md).

# Shared state

- Update [status](docs/STATUS.md) after each milestone with actual test results, remaining work, and exact [upstream progress](docs/UPSTREAM_SYNC.md). Record decisions in [DECISIONS.md](docs/DECISIONS.md).
- Use the `rust-quality` skill and `python scripts/audit-baseline.py` for Rust work. Record the raw strict audit state. Reserve the full ohmyrust gate for significant integration or release verification. Preserve the versioned native extension protocol and compatibility runtime. Keep batches small and avoid new production panics, silent error drops, and locks across await.
- OpenCode subagents inherit the selected model. Give each agent explicit file ownership, delegate independent work only, and limit concurrent implementation agents to three. The main agent reviews changes and verification.
- Ask before adding a dependency or changing GitHub settings. Creating a remote repository, pushing, opening a remote PR, merging, and publishing a release require explicit authorization.
- One change per PR. Name the upstream commits or `unsupported.rs` entries it closes.
