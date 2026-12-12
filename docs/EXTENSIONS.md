# ThisPi extensions

ThisPi starts a native extension as a child process. The executable registers tools, slash commands, events, providers and virtual models using newline-delimited JSON-RPC 2.0. Keep stdout for protocol messages and use SDK logging on stderr. Native uses a Rust host and protocol v1, with a package manager that supports local bundles and explicitly configured signed registries. Compatibility builds can still execute legacy JavaScript and TypeScript extensions. [Wire protocol](extensions/native-protocol.md) · [Architecture](ARCHITECTURE.md#native-extensions)

```powershell
pi plugin list
pi plugin inspect hello
pi plugin disable hello
pi plugin enable hello
pi plugin remove hello
```

Changes to installed packages or activation apply on `/reload` or the next ThisPi launch. A process that exits unexpectedly causes pending requests to fail and its tools to be removed from the active registry. Reload starts a new process. Keep an extension's working state in process or save it explicitly through a documented API.

## Native Swarm

Use `/swarm <task>` to start a Swarm in this conversation. The coordinator splits independent work among named workers and coordinates through `swarm`, `post_message`, `read_board`, and `swarm_wait`. A new worker receives a brief and its own conversation. The same worker can take follow-up work through `@name` while retaining its context. Workers share the selected model unless pinned to another, inherit the coordinator’s active built-in tools, and run within `pi.exe`. Up to eight worker turns can run concurrently.

The shared board supports numbered posts, channels, `[checkpoint]` and `[done]` updates, and `@name`, `@all`, and `@#channel` addressing. In saved sessions, ThisPi stores board and roster data alongside the session directory. `workspace: "share"` and `workspace: "branch"` create Git worktrees from `HEAD`. Killing a worker can remove a clean worktree created during this run. Dirty worktrees and branches are retained.

`/swarm status` lists workers. `/swarm board [since]` shows the shared feed, `/swarm overview` shows the structured Swarm Overview (`view.json`), `/swarm feedback <text>` records user preferences and relays them to `@narrator`, `/swarm inspect <name>` shows a worker, and `/swarm kill <name>` ends its membership. `/swarm stop` stops the workers and removes the Swarm tools from the current conversation. Use `pi extensions disable builtin:swarm` to disable the feature.

Adding a `monitor` worker activates a zero-token local stall detector that watches all channels, re-pings unanswered mentions, escalates stuck work or unread posts to `@coordinator [stall]`, and goes dormant automatically after `[done]`. Adding a `narrator` worker runs an overview-only observer (`update_overview` without `post_message` or edit/shell tools) that maintains `view.json` and `prefs.md`. Model quota/rate-limit errors pause the worker without auto-retrying, post a `[quota]` warning to `@coordinator`, mark the model exhausted in `swarm(action:"models")` until reset, and block new assignments on that model until reset or model switch. ThisPi uses its own terminal sidebar and adapts the Antigravity coordinator, worker, monitor, and narrator workflows to the Native runtime instead of shipping a separate web sidecar.

## Native CompactV2

Use `/compactv2 [instructions]` for OpenCode v2 style fast, prompt-cache-preserving compaction alongside the standard upstream `/compact` command. CompactV2 keeps the live `system_prompt`, active `tools`, message prefix, and session affinity intact so providers reuse the warm prompt cache instead of flattening and re-prefilling the entire conversation. It runs a single summary call with `thinking: "low"` by default, validates required structured headings (`## Objective`, `## Work State`, `## Next Move`, `## Relevant Files`, `## Important Context`) with a single template nudge on miss, preserves `<read-files>` and `<modified-files>`, and falls back to progressive oldest-first flattening only on context overflow without ever dropping the newest exchange.

Configure it via `/compactv2 status|auto on|off|background on|off|thinking <level>|keep <tokens>|reserve <tokens|auto>|lead <tokens>|model <provider/id|inherit>|reset` or the `compactV2` object in `settings.json`. Turning `/compactv2 auto on` routes automatic threshold and overflow compaction (plus warm-cache background precomputation) through CompactV2 even if native `compaction.enabled` is turned off. CompactV2 writes standard Pi `compaction` session entries and runs the existing `session_before_compact` / `session_compact` hooks. Use `pi extensions disable builtin:compactv2` to disable it.

## Fullscreen workspace panel

Use `/sidebar` to enter fullscreen or toggle the panel. At 104 columns by 18 rows or larger, it shows the ThisPi logo and version, workspace, Git branch, selected model, agent state, Swarm and Todo. Click a worker for its live tool activity, brief, and recent posts, click **Board** for the shared feed, or click **Overview** for the structured narrator/synthesized summary. The panel yields the transcript width to inline images and smaller viewports. Use `/todos` to view tasks and `pi extensions disable builtin:todo` to turn off the built-in Todo tool.

Todo reads the existing `rpiv-todo-state` entries on the active session branch. Native skips the legacy `marketplace:todo` and `marketplace:subagents` executables while keeping their cached packages available to Compatibility builds.

## Windows Native profile

`pi` runs Native ThisPi from `%USERPROFILE%\.local\bin` and uses the default `%USERPROFILE%\.pi\agent` profile. Todo, Swarm, and CompactV2 run inside `pi.exe`, and the cached signed `web-search` package loads with `PI_MARKETPLACE_URL` unset. The legacy `todo` and `subagents` `v0.5.28` packages remain cached on disk for Compatibility builds.

```powershell
pi
pi plugin list
```

Use `/todos` to view tasks, `/swarm <task>` for explicit delegation, and `/sidebar` to toggle the fullscreen workspace panel.

`web-search` registers `web_search` and `url_context`. Use `/web-search` to store an Exa, Tavily, or Firecrawl provider key for both tools. With no separate search provider configured, Native can run `web_search` through the current OpenAI Responses model when its endpoint supports the provider’s web search tool. The host makes that request with the session’s resolved credentials. The default profile also keeps its existing authentication, model configuration, sessions and three `context-mode` skills. The `context-mode` executable entry is disabled. [Windows verification](STATUS.md#2026-12-11-windows-essential-extensions)

<a id="official-rust-collection"></a>

## Legacy signed Rust collection

The `yannelli/pi-rust-extensions` marketplace published 30 entries at `v0.5.28`, including all eleven priorities below. The pinned source uses `pi-ext-sdk` `0.5.28`. The index declares schema 1, stdio JSON-RPC protocol 1 and minimum host `0.9.2`. The Windows x64 ZIP contains the shared `pi-rust-ext.exe`, which selects an extension by its first argument. ThisPi verifies the Ed25519 index signature and the archive size and SHA-256, then generates its `pi.native` package declaration. The signed release uses legacy declarations without managed permissions or a signed executable digest. ThisPi's local `pi.plugin` format remains available for managed bundles. [Pinned source](https://github.com/yannelli/pi-rust-extensions/tree/a56a57a1d2602a1af08861c754c00d8255d2041b) · [Published assets](https://github.com/yannelli/pi-rust-extensions/releases/tag/v0.5.28) · [Marketplace formats](PLUGIN_MARKETPLACE.md)

To browse, set `PI_MARKETPLACE_URL` to the legacy release base in the current shell. Use `plugin search <name>` to discover an entry and `plugin info <name>@v0.5.28` to verify its signed release and Windows availability. Install a reviewed entry through `plugin install marketplace:<name>@v0.5.28 --trust`. The Windows asset and protocol version establish package availability. The runtime checks below establish which workflows are ready. [Use the legacy registry](PLUGIN_MARKETPLACE.md#use-the-legacy-registry)

| Priority | Native compatibility evidence and limits |
| --- | --- |
| `todo` | Native uses the built-in Todo and reads the same session snapshots. Compatibility can load the cached package. |
| `background-tasks` | Source includes a Windows process path. Test detached launch, notification, reconnect and cancellation with an explicitly chosen shell before enabling. |
| `compactor` | Uses session history, compaction hooks and optional model completion. Validate the event results and resulting transcript before enabling. |
| `tool-results` | Uses tool-result hooks and session state. Validate content replacement, recall and redaction before enabling. The older trust query falls back to untrusted when the snapshot supplies no grant. |
| `permissions` | Uses tool-call decisions and Windows rule sources. Verify deny and ask behavior in the intended UI mode before relying on it for enforcement. |
| `subagents` | Native uses built-in Swarm with live sidebar inspection. Compatibility can load the cached package. |
| `workflows` | Requires child Pi launch and workflow resources. Planning and model selection call the same legacy model-list method. Validate those paths before enabling. |
| `observational-memory` | Model lookup has a legacy `ctx.modelRegistry.find` fallback. Test observer completion, compaction and replay against a local model fixture before enabling. |
| `deferred` | Its editor uses legacy context queries and writes settings under its own upstream key. Native permission and namespace rules limit that path. |
| `lens` | Runs configured formatters and LSP servers. Validate Windows tool discovery, executable selection and trusted project behavior before enabling. |
| `rewind` | Requires Git and calls `ctx.navigateTree` through the legacy bridge. Keep it out of the initial selection while session and file restoration parity is open. |

The `pi-rust/rpi-package` collection uses its own `release.json` bundles and `rpi-plugin-sdk` ABI libraries (`.dll` or `.dylib`). Its package layouts are references for grouping skills and commands. ThisPi loads executable children through protocol v1. [Package reference](https://github.com/pi-rust/rpi-package/tree/f17ccf79a551adde0f588b21c742534b0b07b7af)

- [Develop a Rust plugin](PLUGIN_DEVELOPMENT.md)
- [Migrate a JavaScript or TypeScript extension](LEGACY_EXTENSION_MIGRATION.md)
- [Install and publish through a marketplace](PLUGIN_MARKETPLACE.md)
- [SDK and host compatibility](SDK_COMPATIBILITY.md)
- [Trust and process boundaries](EXTENSION_SECURITY.md)
