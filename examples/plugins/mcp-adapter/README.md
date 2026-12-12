# MCP Adapter

`thispi_mcp_echo` sends its `message` argument to the `echo` tool on the ThisPi MCP server named `example`. Configure `example` in ThisPi's `mcp.json` with a server that exposes `echo` and accepts an object with a string `message` property. ThisPi manages the connection and applies a 15-second call timeout. The plugin returns the MCP content and error flag, and includes any structured content under `details.structuredContent`. A host RPC failure is reported as a tool execution error.

From this directory, test, build, and install the plugin.

```powershell
cargo test --locked
cargo build --release --locked
pi plugin install . --trust
```

The protocol tests use an in-memory host to exercise success and failure replies without an MCP server. See the [MCP configuration guide](../../../crates/pi-coding-agent/docs/mcp.md) for server configuration.
