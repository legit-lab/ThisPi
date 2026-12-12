# Settings

Settings load from `<agent dir>/settings.json` (normally `~/.pi/agent/settings.json`). A trusted project's `.pi/settings.json` overrides global values. In a git worktree, see [Git worktrees](#git-worktrees).

## Custom self-update command

`selfUpdateCommand` in the global settings is an array containing the program and its arguments. `PI_SELF_UPDATE_COMMAND` takes precedence when it contains a command. The environment value is split on whitespace. Use the array for arguments containing spaces.

`pi update --self` checks the configured Rust release source before invoking the command. `--force` invokes it even when the version matches. Arguments can contain `{packageName}` for `pi-coding-agent`, `{version}` for the target release and `{installSpec}` for `packageName@version`. Pi checks the installed executable and `pi --version` on `PATH` before reporting success.

Set `THISPI_RELEASE_REPO` to `owner/repository` when building or running a distribution with its own GitHub releases. Startup version checks and `pi update --self` use this repository. Without a configured repository, startup skips the check and `pi update --self` reports that the release source is missing.

## List overflow

`listOverflow` is a pi-rust setting for selectable TUI lists. Set it in `settings.json`, or open `/settings` and change **List overflow**. Menu changes save globally and apply immediately; a trusted project's override takes precedence.

```json
{
  "listOverflow": "wrap"
}
```

| Value | Behavior |
| --- | --- |
| `"truncate"` (default) | Keep one line per item and show `…` when text does not fit. |
| `"wrap"` | Continue long items on following lines, aligned under the item's text. The viewport keeps the selected item together. Mouse clicks on continuation lines select that item. |
| `"scroll"` | Truncate other items. Pause for one second, scroll the selected item's overflowing text horizontally, pause at the end, return to the start, and repeat. |

`PI_REDUCED_MOTION=1` makes `"scroll"` behave as `"truncate"`. The scroll timer runs while an overflowing selected row is rendered and stops when it fits or the list closes.

`listOverflow` applies to these lists:

- Command and extension selection menus.
- Settings and config resources.
- Sessions, the session tree, and user messages.
- Model and provider selectors.
- The extensions browser.

Native extensions can read the same key with `host.settings::<String>("listOverflow")` and fit their own lists.

## Provider identity

`providerIdentity` chooses how requests to model providers identify the client. Set it in `settings.json`, or open `/settings` and change **Provider identity**. A trusted project's value overrides the global one.

```json
{
  "providerIdentity": "pi-rust"
}
```

| Value | `User-Agent` | Attribution |
| --- | --- | --- |
| `"pi"` (default) | `pi/<upstream version> (<platform>; rust; <arch>)`. The version is the upstream pi release that pi-rust has parity with (`syncedVersion` in [`docs/parity/upstream.json`](../../../docs/parity/upstream.json)). | pi, `https://pi.dev` |
| `"pi-rust"` | `ThisPi/<version> (<platform>; rust; <arch>)` | ThisPi and the configured `THISPI_RELEASE_REPO` URL. |

Attribution headers, such as OpenRouter's `HTTP-Referer` and `X-OpenRouter-Title`, require `enableInstallTelemetry` or `PI_TELEMETRY=1`. For the ThisPi identity, they also require a configured release repository.

## Session sharing

`/share` uploads the current session. By default it uses Radius when you are signed in to it, or a secret GitHub gist viewed on pi.dev. Set `PI_SHARE_URL` to enable a compatible account service. The interactive command offers a first-use choice when that service is configured and you have yet to choose a destination or viewer.

`sessionShareDestination` chooses where. Set it in `settings.json`, or open `/settings` and change **Session share destination**.

| Value | Behavior |
| --- | --- |
| `"auto"` (default) | The configured account service when signed in and the corresponding viewer is selected, then Radius when signed in, then a secret GitHub gist. |
| `"pi-rust"` | The account service configured by `PI_SHARE_URL`. `/share` signs you in if needed. |
| `"radius"` | A Radius artifact. Run `/login radius` first. |
| `"gist"` | A secret GitHub gist, created with the `gh` CLI. |

An account share uploads the HTML export, up to 25 MiB, and displays the returned URL. For a compatible service, `/share` shows a device code and a sign-in URL. ThisPi saves the token for that origin in `<agent dir>/pi-rust-account.json`. Use `/logout` to clear the account sign-in.

The existing account sharing settings apply to configured services that support them.

| Setting | Values | Effect |
| --- | --- | --- |
| `sessionShareExpiry` | `"never"` (default), `"1h"`, `"1d"`, `"7d"`, `"30d"` | Requests deletion after the selected interval. |
| `sessionShareVisibility` | `"link"` (default), `"private"` | Requests visibility for anyone with the link or just the signed-in owner. |

`sessionShareViewer` chooses the page that gist links open:

| Value | Link |
| --- | --- |
| `"pi.dev"` (default) | `https://pi.dev/session/#<gist id>`, as upstream pi |
| `"pi-rust"` | The `PI_SHARE_VIEWER_URL` viewer, with the pi.dev viewer as fallback. |

Environment variables:

- `PI_SHARE_URL` configures the origin for account sign-in and uploads.
- `PI_SHARE_VIEWER_URL` replaces the gist viewer base URL, whatever `sessionShareViewer` says.

## Git worktrees

In a linked git worktree (`git worktree add`), pi reads each project entry from the worktree first. When the worktree does not have it, pi reads the main checkout's copy at the same path. Thus untracked project settings, such as a `.pi/settings.json` or `.pi/mcp.json` that git ignores, apply in every worktree of the repository.

- Files: `.pi/settings.json`, `.pi/mcp.json`, `.pi/SYSTEM.md`, and `.pi/APPEND_SYSTEM.md`.
- Folders: `.pi/skills`, `.pi/prompts`, `.pi/extensions`, and `.pi/themes`. A folder in the worktree replaces the main checkout's folder of the same name.
- Relative package and resource entries, `pi config` overrides, and project package installs resolve from the folder of the `settings.json` that applies. A change to project settings in a worktree without its own file updates the main checkout's file.
- A saved trust decision for a folder in the worktree wins. Otherwise the decision for the main checkout (or its closest parent) applies, then the decisions for the parents of the worktree folder.
- Native extensions read `.pi/ext/<name>.json` with the same fallback.
