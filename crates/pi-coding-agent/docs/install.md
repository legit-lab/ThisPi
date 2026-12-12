# Install

Set `THISPI_RELEASE_REPO` to the GitHub `owner/repo` that publishes your ThisPi builds. The GitHub examples below use that setting. To install from a mirror, set `PI_RELEASES_URL` to its releases base URL and run the installer from your checkout.

## Install script

Replace `OWNER/REPO` with your release repository.

**Linux and macOS**

```sh
export THISPI_RELEASE_REPO='OWNER/REPO'
curl -fsSL "https://raw.githubusercontent.com/$THISPI_RELEASE_REPO/main/install.sh" | sh
```

**Windows (PowerShell)**

```powershell
$env:THISPI_RELEASE_REPO = 'OWNER/REPO'
irm "https://raw.githubusercontent.com/$env:THISPI_RELEASE_REPO/main/install.ps1" | iex
```

From a checkout, run `sh ./install.sh` on Linux or macOS, or `.\install.ps1` in PowerShell on Windows.

The script downloads the latest release for your platform and checks the archive against `SHA256SUMS`. It installs `pi` in `~/.local/bin`. On Windows, it installs `pi` in `%LOCALAPPDATA%\Programs\pi` and adds that folder to your user `Path`.

The scripts do not use sudo or send telemetry. `pi update --self` updates a release installation.

### Script options

| Variable | Effect |
| --- | --- |
| `THISPI_RELEASE_REPO` | GitHub release repository in `owner/repo` form. |
| `PI_RELEASES_URL` | Explicit release mirror URL. Takes precedence over `THISPI_RELEASE_REPO`. |
| `PI_VERSION` | Select a release by version or `v`-prefixed tag. Defaults to `latest`. |
| `PI_INSTALL_DIR` | Install `pi` in this directory. |

Use a directory outside `~/.cargo/bin` for release installs. `pi update --self` treats a binary there as a Cargo installation.

The mirror must serve `latest/download/SHA256SUMS`, `download/<tag>/SHA256SUMS`, and `download/<tag>/<archive>`.

For a specific release, run `PI_VERSION=vX.Y.Z sh ./install.sh`. In PowerShell, set `$env:PI_VERSION = 'vX.Y.Z'` before running `install.ps1`. Substitute the tag you want to install.

## Homebrew

If your release publisher provides a Homebrew tap, replace `OWNER/TAP` with its tap name. The formula supports macOS and Linux on x86_64 and arm64.

```sh
brew install OWNER/TAP/pi
```

The formula installs the release archive for your platform. Use `brew upgrade OWNER/TAP/pi` to update a Homebrew installation.

## Manual install

Each release has one CLI archive per target and a `SHA256SUMS` file. Each archive contains a `pi-vX.Y.Z-<target>/` folder with `pi` or `pi.exe`, `README.md`, `CHANGELOG.md`, and license files.

| Platform | Target |
| --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-musl` |
| Linux arm64 | `aarch64-unknown-linux-musl` |
| Linux armv7 (32-bit) | `armv7-unknown-linux-musleabihf` |
| macOS Apple silicon | `aarch64-apple-darwin` |
| macOS Intel | `x86_64-apple-darwin` |
| Windows x86_64 | `x86_64-pc-windows-msvc` |
| Windows arm64 | `aarch64-pc-windows-msvc` |

### Linux and macOS

The Linux binaries are static and also run on Termux.

```sh
# Pick your target from the table.
target=x86_64-unknown-linux-musl
api="https://api.github.com/repos/$THISPI_RELEASE_REPO/releases/latest"
base="https://github.com/$THISPI_RELEASE_REPO/releases/download"

tag=$(curl -fsSL "$api" \
  | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p')
file="pi-$tag-$target.tar.gz"

curl -fsSLO "$base/$tag/$file"
curl -fsSLO "$base/$tag/SHA256SUMS"

# On macOS, use shasum -a 256 -c - in place of sha256sum -c -.
awk -v file="$file" '$2 == file' SHA256SUMS | sha256sum -c - && tar -xzf "$file"

# ~/.local/bin must be on PATH.
mkdir -p ~/.local/bin \
  && install -m 755 "pi-$tag-$target/pi" ~/.local/bin/pi
pi --version
```

If macOS stops `pi` after a browser download, run `xattr -d com.apple.quarantine pi`.

### Windows

```powershell
# For Windows arm64, use aarch64-pc-windows-msvc.
$target = "x86_64-pc-windows-msvc"
$api = "https://api.github.com/repos/$env:THISPI_RELEASE_REPO/releases/latest"
$base = "https://github.com/$env:THISPI_RELEASE_REPO/releases/download"

$tag = (Invoke-RestMethod $api).tag_name
$file = "pi-$tag-$target.zip"
Invoke-WebRequest "$base/$tag/$file" -OutFile $file
Invoke-WebRequest "$base/$tag/SHA256SUMS" -OutFile SHA256SUMS
$expected = Get-Content SHA256SUMS | ForEach-Object {
  $hash, $name = $_ -split '\s+', 2
  if ($name -eq $file) { $hash }
}
if ((Get-FileHash $file -Algorithm SHA256).Hash -ne $expected) { throw "Checksum mismatch for $file" }
Expand-Archive $file -DestinationPath "$env:LOCALAPPDATA\pi" -Force
$bin = "$env:LOCALAPPDATA\pi\pi-$tag-$target"
[Environment]::SetEnvironmentVariable(
  "Path",
  "$([Environment]::GetEnvironmentVariable('Path', 'User'));$bin",
  "User"
)
```

Open a new terminal to pick up the user `Path` change.

### GitHub CLI

Substitute a target from the table to download its latest archive.

```sh
gh release download --repo "$THISPI_RELEASE_REPO" --pattern '*<target>*'
```

Verify the signed build provenance from the Release workflow.

```sh
gh attestation verify "pi-$tag-$target.tar.gz" --repo "$THISPI_RELEASE_REPO"
```

On Windows, use the `.zip` file name.

## Update

- `pi update --self` replaces a release installation with the latest release.
- `brew upgrade OWNER/TAP/pi` updates a Homebrew installation.
- `pi update --models` updates the model catalogs.

## Build from source

Use current stable Rust. The locked workspace includes dependencies that require Rust 1.97 or newer. Set `THISPI_RELEASE_REPO` before running Cargo to embed your release repository in the build.

```sh
cargo install --locked --no-default-features --features native --path crates/pi-coding-agent
```

For legacy JavaScript or TypeScript extensions, build the Compatibility profile with `cargo install --locked --features compatibility --path crates/pi-coding-agent`. [Profiles and migration](../../../docs/EXTENSIONS.md)
