<p align="center">
  <img alt="ThisPi logo" src="docs/assets/thispi-logo.svg" width="96">
</p>

<h1 align="center">ThisPi</h1>

<p align="center">
  A native Rust distribution of the <a href="https://github.com/earendil-works/pi">pi</a> coding agent harness, built on <a href="https://github.com/yannelli/pi-rust">yannelli/pi-rust</a>.
</p>

<p align="center">
  Single binary · Compatible with <code>~/.pi/agent</code> · Native Swarm, CompactV2, MCP &amp; Fullscreen TUI
</p>

---

**ThisPi** is built on top of the Rust port [`yannelli/pi-rust`](https://github.com/yannelli/pi-rust) and uses the original TypeScript [`earendil-works/pi`](https://github.com/earendil-works/pi) coding agent as its behavioral reference. It reads the same `~/.pi/agent` configuration, JSONL session trees, settings, and RPC/JSON event streams, and adds native in-process multi-agent orchestration, prompt-cache-preserving compaction, and a clickable fullscreen workspace panel.

<p align="center">
  <img alt="ThisPi fullscreen TUI walkthrough: Swarm workers, live inspector, shared board, Narrator Overview, and CompactV2" src="docs/assets/thispi-demo.gif" width="960">
</p>

<p align="center">
  <sub>Recorded from ThisPi's fullscreen TUI layout (<a href="docs/assets/tui-preview.html">interactive HTML preview</a>).</sub>
</p>

## Architecture & Build Profiles

One binary bundles the streaming multi-provider LLM client (`pi-ai`), the stateful tool-calling loop (`pi-agent`), the differential terminal UI (`pi-tui`), the MCP client (`pi-mcp`), and the `pi` CLI (`pi-coding-agent`).

ThisPi ships in two explicit Cargo feature profiles:

| Profile | Build command | Extension host | JavaScript engine |
| --- | --- | --- | --- |
| **Native** (default distribution) | `cargo build --locked -p pi-coding-agent --bin pi --no-default-features --features native` | Built-in Rust extensions + external Rust SDK plugins over JSON-RPC v1 stdio | None (`cargo tree` has zero JS engine or launcher edges) |
| **Compatibility** | `cargo build --locked -p pi-coding-agent --bin pi --no-default-features --features compatibility` | Upstream TypeScript/JavaScript extensions + native Rust plugins | Embedded QuickJS by default; optional Node.js 22+ (`--extension-runtime node\|auto`) |

See [Extension profiles](docs/EXTENSIONS.md), [Legacy extension migration](docs/LEGACY_EXTENSION_MIGRATION.md), [Parity evidence](docs/PARITY.md), and [Project status](docs/STATUS.md).

## Fullscreen Workspace, Diffs & Todo

The interactive TUI uses differential rendering with a toggleable right sidebar (`/sidebar`) showing the active repository, branch, model, agent state, Swarm activity, and persistent task list (`builtin:todo`, `/todos`). Subagent delegation (`subagent_session`) runs `explore`, `general`, `advisor`, and `build` roles in-process with live tool-step visibility and zero extra OS processes.

<p align="center">
  <img alt="ThisPi fullscreen workspace with edit diff, cargo test output, and right sidebar" src="docs/assets/thispi-workspace.png" width="960">
</p>

## In-Process Multi-Agent Swarm (`builtin:swarm`)

Run `/swarm <task>` to coordinate named workers inside the same `pi` process. Workers inherit active built-in tools and permissions, keep independent session histories, and communicate through a sequence-numbered shared board with channels (`#main` plus scoped channels).

- **Isolated worktrees:** Pass `workspace:"share"` or `workspace:"branch"` to run concurrent writers in dedicated Git worktrees started at `HEAD`; clean worktrees are pruned on `kill`, while dirty worktrees and branches are preserved.
- **Zero-token stall monitor:** `monitor` runs locally without consuming LLM tokens, re-pings unanswered `@mentions` once, escalates stalled members to `@coordinator [stall]`, and sleeps automatically after `[done]`.
- **Structured Narrator Overview:** `narrator` maintains `view.json` and `prefs.md` via `update_overview` without posting to the board; inspect it in the sidebar or with `/swarm overview` and steer it with `/swarm feedback <preference>`.
- **Quota awareness:** `swarm(action:"models")` exposes remaining quota and reset windows, blocks exhausted models on `add`/`model`, posts `[quota]` notices, and parks affected workers for an explicit model switch instead of burning retries.
- **Clickable sidebar:** Click any worker, **Board**, or **Overview** directly in the right panel to inspect live tool steps, token counts, and board posts.

<p align="center">
  <img alt="ThisPi Swarm session with live worker inspector in the right sidebar" src="docs/assets/thispi-swarm.png" width="960">
</p>

## Prompt-Cache-Preserving Compaction (`builtin:compactv2`)

Upstream serial compaction flattens the conversation into a new prompt shape, invalidating the provider's prompt cache and increasing latency on long sessions. `builtin:compactv2` takes an OpenCode v2–style approach:

- **Warm cache prefix:** Sends a single structured compaction nudge on the existing conversation prefix using the session model, keeping the provider's prompt cache hot.
- **Fast by default:** Uses `thinking: "low"` out of the box (configurable via `/compactv2 thinking <level>` or `compactV2.thinking` in `settings.json`).
- **Overflow resilience:** Progressively flattens oldest messages first only if the request approaches context limits, preserving the previous checkpoint and recent turns verbatim.
- **Background precomputation & independent auto mode:** Precomputes ahead of the threshold and lets you toggle `/compactv2 auto on|off` independently of upstream `compaction.enabled`.

<p align="center">
  <img alt="ThisPi CompactV2 single-call cache-preserving compaction and status view" src="docs/assets/thispi-compactv2.png" width="960">
</p>

## Built-in Extensions & Providers

Every built-in extension can be toggled in `settings.json` (`-builtin:<name>`) or via `pi extensions`.

| Extension / Capability | Purpose |
| --- | --- |
| `builtin:swarm` | In-process coordinator/worker swarm, shared board, channels, worktrees, stall monitor, narrator overview, quota tracking |
| `builtin:compactv2` | Cache-preserving single-call compaction, progressive overflow flattening, background precomputation |
| `builtin:todo` | Persistent session task list rendered in the sidebar and `/todos` |
| `builtin:mcp` | Stdio and HTTP MCP client with OAuth, `"lifecycle": "lazy"` startup, and elicitation hooks |
| `builtin:codemode` | Sandboxed tool-orchestration scripting (`pi-codemode`) |
| `builtin:tool-search` | Deferred context and tool discovery (`contextExposure`, `exposure: deferred`) |
| `builtin:llama.cpp` | Local model provider integration |
| Native `web_search` & Providers | Anthropic, OpenAI, Gemini, Bedrock, OpenRouter, Kimi/Moonshot, Cursor, Google Antigravity ACP (including Windows `USERPROFILE` discovery), and ACP registry agents (`/acp`, `--mode acp`) |

## Quick Start

### Build from source

```sh
# Native Rust distribution (recommended)
cargo build --locked --release -p pi-coding-agent --bin pi --no-default-features --features native

# Compatibility build (adds embedded QuickJS / optional Node.js extension host)
cargo build --locked --release -p pi-coding-agent --bin pi --no-default-features --features compatibility
```

See [Install](crates/pi-coding-agent/docs/install.md) for prebuilt release installers (`THISPI_RELEASE_REPO` / `PI_RELEASES_URL` with `SHA256SUMS` verification) and platform notes.

### Run

```sh
# Set an API key (ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, ...)
# or authenticate interactively with /login
export ANTHROPIC_API_KEY=...

# Interactive fullscreen TUI in the current directory
pi

# Non-interactive & integration modes
pi -p "Summarize src/main.rs"           # print mode: run once and exit
pi --mode json -p "List the TODOs"      # newline-delimited JSON event stream
pi --mode rpc                           # JSON-RPC over stdio
pi --mode acp                           # Agent Client Protocol for Zed and editors

# Session & model flags
pi -c                                   # continue latest session in this directory
pi -r                                   # pick a session to resume
pi --model anthropic/claude-sonnet-4-6 --thinking low
pi @notes.md @screenshot.png "What changed?"
cat error.log | pi -p "Explain this error"

# Native Rust SDK plugins
pi plugin list
```

Inside the TUI, type `/` to list slash commands, including `/swarm`, `/compactv2`, `/todos`, `/sidebar`, `/login`, `/mcp`, `/diff`, `/context`, `/tree`, `/review`, `/undo`, and `/export`.

## Configuration & Upstream Compatibility

ThisPi reads the same directory layout as upstream `pi` (override with `PI_CODING_AGENT_DIR`), so existing setups work without migration:

| Path | Contents |
| --- | --- |
| `~/.pi/agent/auth.json` | API keys and OAuth logins from `/login` or `pi auth` |
| `~/.pi/agent/settings.json` | Global settings; `<project>/.pi/settings.json` overrides them in trusted projects |
| `~/.pi/agent/models.json` | Custom providers, base URLs, and model overrides |
| `~/.pi/agent/keybindings.json` | Key bindings |
| `~/.pi/agent/mcp.json`, `<project>/.pi/mcp.json` | MCP servers |
| `~/.pi/agent/{extensions,skills,prompts,themes}/` | Extensions, skills, prompt templates, and themes (`.pi/` and `~/.agents/skills` also supported) |
| `AGENTS.md`, `CLAUDE.md`, `SYSTEM.md`, `APPEND_SYSTEM.md` | Project instructions and system prompt overrides |
| `~/.pi/agent/sessions/` | Sessions stored as upstream-compatible JSONL trees |
| `~/.pi/agent/prompt-history.jsonl` | Persistent prompt history for Up, Down, and Ctrl+R |

<details>
<summary>Detailed differences from upstream TypeScript pi and upstream bug fixes</summary>

### Runtime & Extension Host

- Native Rust plugins declare `pi.plugin` (or `pi.native`) and run as separate child processes over JSON-RPC v1 stdio ([Plugin development](docs/PLUGIN_DEVELOPMENT.md), [Native protocol](docs/extensions/native-protocol.md), [Community registries](docs/PLUGIN_MARKETPLACE.md)).
- In the Compatibility profile, TypeScript/JavaScript extensions run on embedded QuickJS without requiring Node.js (`zlib` gzip/brotli/zstd, `async_hooks`, `net`/`tls`/`http`/`http2`, `vm`, `worker_threads`, `cluster`, bundled `node:sqlite`, `node:test`, `wasi` via `wasmi`). Unsupported APIs throw `ERR_PI_UNSUPPORTED` (tracked in `crates/pi-js/src/unsupported.rs`); native npm addons work via `--extension-runtime auto` or `node` (Node 22+). See [Node backend](docs/agents/node-compat.md#node-backend) and the [extension package audit](docs/parity/extension-packages.md).
- Kimi Code OAuth uses global `.ai` endpoints by default (`KIMI_CODE_OAUTH_HOST=https://auth.kimi.com` for mainland China); Kimi/Moonshot tool schemas infer omitted JSON types from enums and constants.
- MCP supports `"lifecycle": "lazy"` servers and `mcp_elicitation` / `mcp_elicitation_result` hooks ([MCP docs](crates/pi-coding-agent/docs/mcp.md)).
- Deferred context (`contextExposure`, `exposure: deferred` skill frontmatter) keeps skills and extension context entries out of the system prompt until discovered via `tool_search` ([Deferred context](crates/pi-coding-agent/docs/deferred-context.md)).
- Additional TUI/extension capabilities: Mermaid `gantt` and `gitGraph` terminal rendering, `message_display`, `toolRenderers`, `toolResultExpander`, `settings.set` for plugin-scoped keys, `ui.setChatStyle`, and `PI_REDUCED_MOTION=1`.

### Fixes for issues open upstream

- Removing a tool from the initial tool list no longer breaks subsequent Anthropic requests (upstream #11376).
- Bedrock `strict: "prefer"` tools degrade cleanly to non-strict past 16 optional parameters (#11416).
- `modelOverrides` in `models.json` apply to classifier and image models (#11223).
- Pasted text strips escape sequences and bounds unterminated bracketed pastes at 10s / 16 MiB (#11383).
- Plain-JSON MCP HTTP responses enforce `maxMessageBytes` (#11335).
- Codemode scripts may declare top-level `tools` or `console` (#11226).
- `/tree` branch summaries respect the selected thinking level and restore it on resume (#11444, #11451).
- Private-parameter terminal escape sequences (such as mouse reports) are stripped from tool output (#11377).
- `sendUserMessage` from an extension command runs before `pi -p` exits (#11238).
- Unpinned `-e npm:` packages update when newer versions are published (#11375).
- `pi.exec` caps captured command output at 16 MiB and terminates runaway producers (#11360).
- `pi-env` re-establishes directory watches when the kernel drops a watch on a live inode (#11342).

</details>

## Workspace Crates

| Crate | Responsibility |
| --- | --- |
| [`pi-ai`](crates/pi-ai) | Upstream-compatible message types, streaming events, provider wire protocols, OAuth, model registry, and catalogs |
| [`pi-agent`](crates/pi-agent) | Tool-calling agent loop, argument validation, and stateful `Agent` |
| [`pi-tui`](crates/pi-tui) | Differential terminal UI, editor, markdown/Mermaid rendering, diffs, images, and layout components |
| [`pi-coding-agent`](crates/pi-coding-agent) | Built-in tools, sessions, `builtin:swarm`, `builtin:compactv2`, `builtin:todo`, interactive TUI, print/JSON/RPC/ACP modes, and `pi` CLI |
| [`pi-mcp`](crates/pi-mcp) | Stdio/HTTP MCP client, OAuth, lazy lifecycle, and server manager |
| [`pi-codemode`](crates/pi-codemode) | Sandboxed JavaScript runtime for tool-calling scripts |
| [`pi-js`](crates/pi-js) | Embedded QuickJS with Node-compatible modules and TypeScript loader (Compatibility profile) |
| [`pi-chord`](crates/pi-chord) | Composition runtime for services, replicated state, RPC, and plugins |
| [`pi-embedded`](crates/pi-embedded) | In-process `pi` sessions for Rust and C hosts (`include/pi_embedded.h`) |
| [`pi-durable`](crates/pi-durable) | Durable sessions (memory, SQLite, JSONL) and core coding tools |
| [`pi-env`](crates/pi-env), [`pi-env-daemon`](crates/pi-env-daemon) | Remote SSH execution environments and remote daemon for `pi-durable` |
| [`pi-protocol`](crates/pi-protocol), [`pi-client`](crates/pi-client), [`pi-server`](crates/pi-server) | CBOR wire protocol, client, and server over Unix sockets |
| [`pi-schema`](crates/pi-schema), [`pi-telemetry`](crates/pi-telemetry) | JSON Schema validation/coercion and vendor-neutral telemetry contracts |
| [`pi-evals`](crates/pi-evals) | Behavioral eval harness (unpublished) |

## Documentation

| Document | Contents |
| --- | --- |
| [Install](crates/pi-coding-agent/docs/install.md) | Release installers, checksum verification, and building from source |
| [Interactive commands](crates/pi-coding-agent/docs/commands.md) | `/diff`, `/context`, `/export`, `/init`, `/review`, `/undo`, `/retry`, and prompt history |
| [CLI reference](crates/pi-coding-agent/docs/cli.md) | `pi completion`, `pi doctor`, `pi sessions`, `pi stats`, run limits, structured output, and `pi extensions` |
| [ThisPi extensions & plugins](docs/EXTENSIONS.md) | Native vs Compatibility profiles, Swarm, CompactV2, and Rust SDK plugins |
| [Extension marketplace](crates/pi-coding-agent/docs/marketplace.md) | Search, install, update, and remove native Rust extensions |
| [Providers](crates/pi-coding-agent/docs/providers.md) | Wire protocols, OAuth logins, Cursor, Google Antigravity, OpenRouter, and account model lists |
| [ACP mode & agents](crates/pi-coding-agent/docs/acp.md) | `pi --mode acp` for editors and [ACP providers](crates/pi-coding-agent/docs/acp-providers.md) |
| [Terminal & themes](crates/pi-coding-agent/docs/terminal.md) | Themes, notifications, and terminal integrations |
| [Docs index](docs/INDEX.md) | Full index of playbooks, parity docs, and protocol notes |

## Development

Tests run offline against `pi_ai::providers::faux` and local mock HTTP servers — no API keys or network access required.

```sh
cargo fmt --all -- --check
cargo clippy --locked -p pi-coding-agent --no-default-features --features native --lib --bin pi --no-deps -- -D warnings
cargo test --locked -p pi-coding-agent --no-default-features --features native --lib
python scripts/audit-baseline.py
```

See [Build hygiene](docs/BUILD_HYGIENE.md) for scoped verification and cache reuse rules. To regenerate the README screenshots and animated GIF from [`docs/assets/tui-preview.html`](docs/assets/tui-preview.html), run `python scripts/render-readme-media.py`.

## Releases

Versions follow [Semantic Versioning](https://semver.org/) derived from [Conventional Commits](https://www.conventionalcommits.org/) via `cargo xtask`:

- `fix:`, `perf:`, `revert:` → patch
- `feat:` → minor (patch before `1.0`)
- `feat!:`, `fix!:`, or `BREAKING CHANGE:` → major (minor before `1.0`)

```sh
cargo xtask plan                 # next version and release decision
cargo xtask prepare 0.13.0       # bump workspace version and CHANGELOG.md
cargo xtask notes 0.13.0         # print release notes
```

## License

MIT. ThisPi is built on [yannelli/pi-rust](https://github.com/yannelli/pi-rust), a Rust port of [pi](https://github.com/earendil-works/pi) by Mario Zechner. See [LICENSE](LICENSE).

<details>
<summary>Third-party notices included in release archives</summary>

| Component | Upstream source | License |
| --- | --- | --- |
| ACP mode | [pi-acp](https://github.com/svkozak/pi-acp) by Sergii Kozak | [`LICENSE-pi-acp`](crates/pi-coding-agent/src/acp/LICENSE-pi-acp) |
| ACP wire types | [Agent Client Protocol schema](https://github.com/agentclientprotocol/agent-client-protocol) 0.13.7 | [`LICENSE-agent-client-protocol-schema`](crates/pi-coding-agent/src/acp/schema/LICENSE-agent-client-protocol-schema) |
| Terminal mode & size handling | [crossterm](https://github.com/crossterm-rs/crossterm) 0.29.0 | [`LICENSE-crossterm`](crates/pi-tui/src/process_terminal/LICENSE-crossterm) |
| JavaScript runtime modules | [Node.js](https://github.com/nodejs/node) | [`LICENSE-node`](crates/pi-js/src/js/LICENSE-node) |
| JSON syntax diagnostics | [V8](https://github.com/nodejs/node/tree/v22.12.0/deps/v8) | [`LICENSE-v8`](crates/pi-js/src/js/LICENSE-v8) |
| MCP OAuth port | [MCP TypeScript SDK](https://github.com/modelcontextprotocol/typescript-sdk) | [`LICENSE-mcp-typescript-sdk`](crates/pi-mcp/src/oauth/LICENSE-mcp-typescript-sdk) |
| Project context warning colors | [chalk](https://github.com/chalk/chalk) 6.0.0 by Sindre Sorhus | [`LICENSE-chalk`](crates/pi-coding-agent/src/extensions/js/LICENSE-chalk) |
| Settings JSON error messages | [V8](https://github.com/v8/v8) (BSD 3-Clause) | [`LICENSE-v8-settings`](crates/pi-coding-agent/src/settings/LICENSE-v8) |
| Edit diffs & word highlights | [jsdiff](https://github.com/kpdecker/jsdiff) 8.0.4 by Kevin Decker (BSD 3-Clause) | [`LICENSE-jsdiff`](crates/pi-durable/src/diff/LICENSE-jsdiff) |
| Trust-store file locks & cleanup | [proper-lockfile](https://github.com/moxystudio/node-proper-lockfile) 4.1.2, [signal-exit](https://github.com/tapjs/signal-exit) 3.0.7 | [`LICENSE-proper-lockfile`](crates/pi-coding-agent/src/extensions/js/LICENSE-proper-lockfile), [`LICENSE-signal-exit`](crates/pi-coding-agent/src/extensions/js/LICENSE-signal-exit) |

Release archives also include `THIRD-PARTY-LICENSES.md` generated with [cargo-about](https://github.com/EmbarkStudios/cargo-about).

</details>
