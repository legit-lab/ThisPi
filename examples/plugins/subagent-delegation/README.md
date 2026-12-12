# Subagent Delegation

`thispi_delegate` sends a self-contained prompt to a ThisPi subprocess in the current working directory and returns its stdout as a tool response. The subprocess uses print mode with a one-turn limit. It has no tools, sessions, extensions, MCP, project context files, skills, or prompt templates. It uses the CLI's normal provider configuration and can make a live model request when invoked in a real session.

The executable defaults to `pi` on `PATH`. Set the build environment variable `PI_CONFIG_NAME` to the installed binary's name for a branded build. Prompts must contain non-whitespace text, fit within 8 KiB, and start with a character other than `@`, which the CLI treats as a file attachment. The host limits execution to 60 seconds and combined stdout and stderr to 64 KiB. A nonzero exit, a stopped process, or truncated output returns an error.

From this directory, test, build for the installed executable name, and install.

```powershell
cargo test --locked
cargo build --release --locked
pi plugin install . --trust
```

The protocol tests use an in-memory host to check the subprocess parameters and returned output without starting a process or contacting a provider.
