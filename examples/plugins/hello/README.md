# Hello World

`thispi_hello` greets a name supplied by the model. `/thispi-hello Ada` greets interactively. The session startup handler writes a debug log to stderr when logging is enabled. Blank names return JSON-RPC invalid parameters.

```powershell
cargo test --locked
cargo build --release --locked
pi plugin install . --trust
```
