# Dynamic tools

This Rust example ports the behavior of the [official Pi v1.9.0 TypeScript example](https://github.com/earendil-works/pi/blob/1a6ac0bd5f435e21e35f1f9314ac24765664820d/packages/coding-agent/examples/extensions/dynamic-tools.ts). `initialize` announces a `session_start` handler and `/add-echo-tool`, but no tools. The event registers `echo_session`; the slash command registers more echo tools in the live host registry.

From the repository root:

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target'
cargo test --locked --manifest-path examples/plugins/Cargo.toml -p dynamic-tools
cargo build --locked --release --manifest-path examples/plugins/Cargo.toml -p dynamic-tools
pi plugin install examples/plugins/dynamic-tools --trust
```

Try `/add-echo-tool Demo_2`, then `/add-echo-tool demo_2` and `/add-echo-tool bad-name`. Expect a registration notice for `demo_2`, a duplicate warning and a usage warning, respectively. Calling `echo_session` with `{"message":"hello"}` returns `[session] hello`; `demo_2` returns `[demo_2] hello`. Both return `details` with `tool` and `prefix` fields. The tests simulate the host, including tool execution, without an LLM or credentials.

The plugin also checks the host's tool names before registering, so it does not intentionally replace a built-in or another extension's tool. It does not report a new `echo_session` registration if the name already exists. Command-added tools are process-local: `/reload` resets them. The managed manifest needs no host permissions for these operations.
