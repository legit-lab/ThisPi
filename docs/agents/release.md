# Release guide

Publish through an explicit workflow dispatch or release tag in the authorized ThisPi repository. Set `THISPI_RELEASE_REPO` to that repository's `owner/repo` for the local commands below. Use `cargo xtask` to update versions and `CHANGELOG.md`.

## Flow

1. Work on a branch. Open a PR to `main`. Use Conventional Commits, because they set the version bump. Refer to the table in the [README](../../README.md#releases).
2. CI must pass on Linux, macOS, and Windows before you merge. Review the full pinned upstream report and relevant behavioral fixtures using the [parity playbook](../parity/README.md).
3. Wait for CI on `main` to pass for the exact source revision. Start the Release workflow on `main` with `dry_run=false`, or push an authorized release tag. The workflow runs the `xtask` parity tests and builds every target before publishing.
4. Check the result:

```sh
gh release list -R "$THISPI_RELEASE_REPO" -L 3
gh release view <tag> -R "$THISPI_RELEASE_REPO" --json assets --jq '.assets[].name'
```

The workflow supplies its own `github.repository` as `THISPI_RELEASE_REPO` for the Rust builds, changelog links, and Homebrew formula. A local `cargo xtask prepare <version>` includes commit links when `THISPI_RELEASE_REPO` is set and uses short commit hashes otherwise.

The optional `homebrew` job writes `Formula/pi.rb` for stable releases. To enable it, set the `THISPI_HOMEBREW_TAP_REPO` repository variable to the authorized tap's `owner/repo` and provide a `HOMEBREW_TAP_TOKEN` secret with Contents write access to that tap.

A complete release has 9 assets: 7 `pi-<tag>-<target>` archives, `SHA256SUMS`, and `pi-env-daemons-<tag>.tar.gz`. The 7 archive targets are x86_64 and aarch64 Linux musl, armv7 Linux musl, x86_64 and aarch64 macOS, and x86_64 and aarch64 Windows.

## When it fails

- If a build or daemon job failed, read its log ([CI triage](ci-triage.md)). For a download or runner error, run `gh run rerun <run-id> -R "$THISPI_RELEASE_REPO" --failed`. The publish job runs after the rerun passes.
- The workflow retries the Android NDK download three times. If the download still fails, rerun the failed job.
- Do not publish by hand. Do not move a tag. Fix the cause, and let the workflow release the next version.

## Dry run

To build every target with no tag and no publish, run the Release workflow by hand with `dry_run` set:

```sh
gh workflow run Release -R "$THISPI_RELEASE_REPO" -f dry_run=true
```
