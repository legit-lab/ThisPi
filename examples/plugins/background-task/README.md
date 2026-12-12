# Background Task

The first session startup in an interactive extension process schedules one notification after three seconds. The session can continue while the timer runs. The notification request has a two-second timeout. Shutdown aborts and joins any pending task. A headless session skips the reminder.

From this directory, build and install the example, then start an interactive ThisPi session.

```powershell
cargo test --locked
cargo build --release --locked
pi plugin install . --trust
```

The protocol tests use an in-memory host and a paused clock to verify delivery and shutdown cancellation.
