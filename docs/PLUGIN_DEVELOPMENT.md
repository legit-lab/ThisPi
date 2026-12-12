# Develop a Rust plugin

Use `pi` on `PATH`. A checkout built with `cargo build -p pi-coding-agent --bin pi` outputs `pi.exe` on Windows. Use its path in place of `pi` when developing from source.

```powershell
pi plugin create my-plugin
Set-Location my-plugin
cargo build --release
pi plugin test
pi plugin validate
pi plugin package
pi plugin inspect .
pi plugin install . --trust
pi plugin list
```

The scaffold uses Cargo for dependencies and the pinned `pi-ext-sdk` builder for handlers. Its test sends JSON-RPC messages through the SDK's in-memory `TestHost`. Generate and commit the plugin's `Cargo.lock` in your own repository if you distribute the source. `plugin build` runs `cargo build --release`. `plugin test` runs `cargo test`. Both use `--locked` when the plugin directory contains a lockfile.

Run build and test commands on source you trust. Cargo can execute build scripts, procedural macros and tests. Inspection and validation read artifacts without running their code.

`plugin package` finds the release binary via Cargo metadata. Supported defaults are a host release build, with binary name matching the plugin ID. Use `--binary <path>` for an explicit host build artifact, including when Cargo uses a target triple in the output path. The same option is supported by local `install` and `update`. The archive contains the sealed manifest and executable. The packaging command performs no build or installation.

## Manifest

The manifest is `package.json` so the existing `pi.native` discovery, package settings and extension filters work with it. `Cargo.toml` describes the Rust build. Update the version in both files for each release. `name` is the stable plugin ID. `author`, `license` and `description` are required. `repository` and `homepage` can supply HTTPS links. Cargo dependencies belong in `Cargo.toml`. Installed package dependencies must be empty.

```json
{
  "name": "my-plugin",
  "version": "0.1.0",
  "description": "Greet someone by name",
  "author": "Your name",
  "license": "MIT",
  "pi": {
    "native": [{"command": "bin/my-plugin"}],
    "plugin": {
      "schemaVersion": 1,
      "protocolVersion": 1,
      "sdkVersion": "0.5.28",
      "minPiVersion": "0.12.45",
      "capabilities": ["tools"],
      "permissions": []
    }
  }
}
```

`capabilities` describes what the plugin implements. Values include `tools`, `commands`, `providers`, `models`, `events`, `hooks`, `backgroundTasks`, `subagents` and `mcp`. Declare permissions for the resources the plugin uses. Packaging inserts the host platform and SHA-256 and writes the executable under `bin/<sha256>/<name>` with `.exe` on Windows. The host checks the package format, compatibility and checksum before startup. [Permission reference](EXTENSION_SECURITY.md)

Use `plugin inspect <archive>` before accepting one from a collaborator. Use `plugin update <archive-or-directory> --trust` for a newer local version. It preserves the installed ID and existing enablement settings. `plugin remove <id>` removes the installed copy. Keep source and release files in a separate directory from the user agent's plugin store.

## Examples

Run the standalone example workspace checks with a shared Cargo target.

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target'
cargo test --locked --manifest-path examples/plugins/Cargo.toml --workspace
cargo build --locked --release --manifest-path examples/plugins/Cargo.toml -p hello
pi plugin package examples/plugins/hello
```

See [Hello World](../examples/plugins/hello/README.md), [Code Review](../examples/plugins/code-review/README.md), [Git Integration](../examples/plugins/git-integration/README.md), [File Search](../examples/plugins/file-search/README.md), [Project Analysis](../examples/plugins/project-analysis/README.md), [Background Task](../examples/plugins/background-task/README.md), [Subagent Delegation](../examples/plugins/subagent-delegation/README.md) and [MCP Adapter](../examples/plugins/mcp-adapter/README.md).

To measure the SDK stdio boundary on Windows, build both example binaries in release mode and run the benchmark with Python 3.

```powershell
cargo build --locked --release --manifest-path examples/plugins/Cargo.toml -p hello -p background-task
python examples/plugins/benchmark.py "$env:CARGO_TARGET_DIR\release\hello.exe" `
    --background "$env:CARGO_TARGET_DIR\release\background-task.exe"
```
