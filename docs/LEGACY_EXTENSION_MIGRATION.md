# Migrate a TypeScript extension to Rust

Keep an unchanged TypeScript or JavaScript extension in the Compatibility profile. To run it in the Native profile, port its executable behavior to a Rust plugin. Native does not load legacy `.ts`/`.js` entry points or run a script-backed `pi.native` command. A compiled Rust plugin is a separate process speaking the same [native protocol v1](extensions/native-protocol.md) in both profiles.

Start with one tool, command or event. Compare its inputs, outputs and lifecycle against a pinned upstream version. The [dynamic tools example](../examples/plugins/dynamic-tools/README.md) uses [Pi v1.9.0's official example](https://github.com/earendil-works/pi/blob/1a6ac0bd5f435e21e35f1f9314ac24765664820d/packages/coding-agent/examples/extensions/dynamic-tools.ts). Use the [pinned SDK](SDK_COMPATIBILITY.md), not the APIs of whichever SDK release is newest.

## Map the APIs

| TypeScript extension | Rust native plugin |
| --- | --- |
| Default export taking `ExtensionAPI` | Build an `Extension::new(id)` and return `.run()` from `main`. Keep stdout for JSON-RPC and log to stderr. |
| `pi.registerTool` at initialization | `Extension::tool(ToolSpec, handler)`. Put the argument JSON Schema in `ToolSpec::parameters`; deserialize the arguments in the handler. Return `ToolResult` for content and details. |
| `pi.registerTool` from `session_start` or a command | `ctx.host().register_tool(spec, handler).await?`. This is a `register.tool` round trip, not part of the `initialize` result. Handle registration errors before reporting success. |
| `pi.registerCommand` and `pi.on` | `Extension::command` and `Extension::on` with `CommandCtx` and `EventCtx`. Return `EventReply` for supported event results or patches rather than mutating a shared JS object. Not every event accepts a patch. |
| `ctx.ui.notify` | `Host::notify_info`, `notify_warning` or `notify_error`, awaited. Dialogs and custom UI have mode-specific limits. Retest in the actual UI mode you support. |
| Tool `signal` and `onUpdate` | `ToolCtx::cancel_token()` and `ToolCtx::update(...)`. Honor cancellation in long operations and keep blocking work out of async handlers. |
| `pi.setSessionName` and `pi.getSessionName` | `Host::set_session_name` and `Host::session_name`. Managed plugins declare `session`. Unlike the JS calls, these are asynchronous RPCs. |
| `pi.appendEntry` and `ctx.sessionManager.getEntries` | `Host::append_entry` and `Host::entries`; declare `session`. Use persistent entries only when state should survive a plugin process restart. |
| `pi.getSettings` and writing plugin settings | `Host::settings` and `Host::set_settings` using the managed plugin's `pi-plugin-<id>` namespace. Declare `settings`. |

The plugin owns its working state. For a handler shared by different commands or events, share only the state you need and do not hold a blocking lock across a host RPC. Replace Node dependencies and direct imports of Pi internals with documented SDK calls or Rust code; there is no general translation layer. Retest event payloads, UI/rendering, model registration and callback behavior before claiming parity. If the pinned SDK and host do not support a required feature, keep that extension in Compatibility until there is a supported replacement.

## Package static resources separately

Skills (`SKILL.md`), prompt templates and JSON themes are data, not extension entry points. Keep them in the normal `skills/`, `prompts/` and `themes/` directories of the project or agent, or declare them as `pi.skills`, `pi.prompts` and `pi.themes` in a separate, data-only Pi package. No Rust rewrite is needed for files that stand alone. If a skill refers to a `.js` file or shell command, that executable dependency does not become native just because the skill is Markdown.

A managed plugin archive v1 carries one sealed `package.json` and one executable. Do not add static assets to that archive or count on `plugin install` to copy neighboring files. If the legacy extension generates paths in a `resources_discover` hook, either move stable assets to the standard resource directories or verify the native event's result contract in both profiles. A returned path does not embed a file in the bundle, and a patch to `resources_discover` is not a substitute for a result.

## Verify the migration

1. Test the plugin with `cargo test --locked` and SDK `TestHost`. Check the `initialize` result, dynamic host requests, handler outputs, invalid inputs and duplicate registrations. This verifies the plugin side of the wire contract; it does not prove that a running CLI discovers or activates the tool.
2. Follow [plugin development](PLUGIN_DEVELOPMENT.md) to build, validate, package and inspect a platform-specific executable. Declare only the needed capabilities and host [permissions](EXTENSION_SECURITY.md). Managed plugins cannot fall back to `pi.call`. Permissions restrict host RPCs, not the executable's OS access.
3. Install trusted artifacts in a disposable agent directory and exercise the same transcript in Compatibility and Native. Remove or disable the original extension in the comparison profile to avoid duplicate registrations. Compare the startup and command behavior, visibility of any new tool, tool output, and `/reload` behavior. Check resources with the plugin switched off to verify that independent data still loads.
4. Keep provider calls out of automated verification: use a local mock or faux provider for an actual tool call, or drive the tool handler through `TestHost` and report that narrower coverage. `--offline` disables startup network operations, not arbitrary plugin IO or a later model request. Record which profile, platform, pinned source and verification layer you actually exercised.
