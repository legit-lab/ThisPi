# Native SDK compatibility

| Contract | Version used by ThisPi |
| --- | --- |
| Stdio JSON-RPC protocol | 1 |
| Managed package declaration | `pi.plugin.schemaVersion` 1 |
| Scaffold and example SDK source | Third-party `pi-ext-sdk` 0.5.28 at `a56a57a1d2602a1af08861c754c00d8255d2041b` |
| Managed package SDK declaration | Stable 0.5.x |

The Rust crate version, manifest schema and protocol version evolve independently. ThisPi rejects an unsupported managed manifest schema, a mismatched protocol or a minimum host newer than the running CLI. The host also verifies the actual protocol version returned by `initialize`. The manifest's SDK version is a declaration. Test the built artifact to verify behavior.

`pi plugin create` writes a Cargo manifest that pins `pi-ext-sdk` from `yannelli/pi-rust-extensions` to the revision above. The examples use the same revision and include a Cargo lockfile. Cargo resolves those sources when building or testing plugins. Running an already installed extension uses its local executable. Marketplace configuration does not affect Cargo dependency resolution. [SDK source and API](https://github.com/yannelli/pi-rust-extensions/tree/a56a57a1d2602a1af08861c754c00d8255d2041b/crates/pi-ext-sdk)

`Extension` registers tools, commands, provider configuration, virtual models and event handlers. Tool argument deserialization and cancellation use the SDK contexts and structured RPC errors. A hook is an event handler that returns `EventReply`. Use `Host::init()` to check an optional feature before using it. `Host` exposes session reads, namespaced settings, notification and process helpers. The [MCP helper](../examples/plugins/support/mcp.rs) uses typed `Host::call_as` for `mcp.callTool`. The [subagent example](../examples/plugins/subagent-delegation/README.md) uses `Host::exec_with` to run ThisPi in tool-free print mode. Background work is plugin-owned and can use a bounded Tokio task with shutdown cleanup.

Legacy `pi.native` and standalone executable entries retain wire version 1. Native supports their typed session, subprocess, MCP and completion methods. Credential and settings access need a managed package with explicit permissions. Managed plugins use typed host methods in place of `pi.call`. On a wire change that removes a field or changes its meaning, the host and SDK need a new protocol version. Additive methods and events use feature negotiation or the standard method-not-found response. [Versioning contract](extensions/native-protocol.md#versioning) · [Profile parity](PARITY.md#phase-4-native-profile)
