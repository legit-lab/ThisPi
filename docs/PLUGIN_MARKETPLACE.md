# Native plugin marketplace

ThisPi works with signed registries selected through `PI_MARKETPLACE_URL`. With the variable unset, installed packages still load and can be listed, enabled, disabled, or removed. Browsing, new installs, and remote update checks require a configured registry. Tags pin the installed release. Use `plugin update` with an unpinned source to follow the registry's latest version. A plugin installed from a local bundle uses the local update command with a newer bundle.

## Use the legacy registry

Choose the legacy release source explicitly for this shell if you need to browse or reinstall one of its packages. The release layout and verification key are recognized for this URL. Existing installations keep their `marketplace:<name>@<tag>` references and native extension IDs.

```powershell
$env:PI_MARKETPLACE_URL = 'https://github.com/yannelli/pi-rust-extensions/releases'
pi plugin search tasks
pi plugin info todo
pi plugin info todo@v0.5.28
pi plugin install marketplace:todo@v0.5.28 --trust
pi plugin list
pi plugin remove marketplace:todo
```

For an unpinned installation, use `pi plugin update marketplace:todo --trust`. Existing `pi install marketplace:...` and `pi extensions` commands use the same marketplace. An explicit registry signature authenticates the index publisher. Review the named publisher and the repository before installing executable code.

## Community registry

Set `PI_MARKETPLACE_URL` to the registry base URL. A URL alone uses the built-in legacy key so that mirrors of the legacy registry continue to verify. For an independently signed registry, set `PI_MARKETPLACE_PUBLIC_KEY` to the operator's key obtained through a trusted channel. The key is standard base64 encoding of the raw 32 bytes, with no PEM wrapper. HTTPS is required for remote sources. Literal loopback HTTP is supported for development. A package can only be updated or replaced in place by a release signed with its installed key.

```powershell
$env:PI_MARKETPLACE_URL = 'https://plugins.example.org/thispi'
$env:PI_MARKETPLACE_PUBLIC_KEY = (Get-Content .\registry-ed25519-public.base64 -Raw).Trim()
pi plugin search
pi plugin info my-plugin
```

The registry is static. For a community registry, serve the latest `index.json` and `index.json.sig` at the base URL and place the same pair for each historical release at `<tag>/index.json` and `<tag>/index.json.sig`. The `.sig` file contains a base64 Ed25519 signature over the exact bytes of its `index.json`. The signed index includes the release tag and minimum Pi version. Asset URLs resolve relative to the index URL or can be absolute. Copies of an index in two directories must resolve to the same assets. Use absolute HTTPS asset URLs, or arrange matching relative paths at each index location.

## Publishing format

Build for each target you list. Place `<binary>.exe` in a ZIP on Windows. Use a gzip-compressed tar containing `<binary>` on Unix. The schema-1 marketplace extracts a release asset and generates a `pi.native` package declaration. Local archives produced by `plugin package` carry managed permissions and install with `plugin install <archive> --trust`. Place the executable at the root of a schema-1 marketplace asset. Downloads are limited to 128 MiB. Extraction allows up to 256 MiB of declared contents and 1,024 entries.

To publish a managed marketplace plugin, add `permissions` to its extension entry (use `[]` for no permissions) and `executableSha256` to each listed target asset. `executableSha256` hashes the extracted executable; the existing `sha256` still hashes the release archive. Both fields are covered by the signed index. ThisPi checks the executable digest at installation and again before loading. An installed managed entry cannot be replaced in place by an entry that omits `permissions`; reinstall explicitly if switching to legacy behavior. Registries that omit these fields retain legacy behavior.

The signed `index.json` uses this shape. Replace the illustrative digest and size with the asset's actual SHA-256 and byte length. `publisher` and `releaseHistory` are optional. `repository` is the publisher's repository identifier. A platform is available when the matching target asset exists.

```json
{
  "schemaVersion": 1,
  "protocolVersion": 1,
  "minPiVersion": "0.12.45",
  "repository": "example/my-plugin",
  "tag": "v0.1.0",
  "releaseHistory": ["v0.1.0"],
  "binaries": {
    "my-plugin": {
      "x86_64-pc-windows-msvc": {
        "url": "https://plugins.example.org/thispi/v0.1.0/my-plugin-windows.zip",
        "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        "executableSha256": "1111111111111111111111111111111111111111111111111111111111111111",
        "size": 12345
      }
    }
  },
  "extensions": [{
    "name": "my-plugin",
    "displayName": "My Plugin",
    "description": "Greet someone by name",
    "publisher": "Example Plugins",
    "version": "0.1.0",
    "binary": "my-plugin",
    "permissions": [],
    "platforms": ["x86_64-pc-windows-msvc"]
  }]
}
```

Use PowerShell to measure the release asset and convert the detached signature to the expected text encoding. Keep the offline signing key outside the directory you upload. Replace `openssl` with your OpenSSL 3 executable if it is outside `PATH`.

```powershell
Compress-Archive -LiteralPath .\my-plugin.exe -DestinationPath .\my-plugin-windows.zip
Get-FileHash .\my-plugin-windows.zip -Algorithm SHA256
Get-FileHash .\my-plugin.exe -Algorithm SHA256
(Get-Item .\my-plugin-windows.zip).Length
openssl pkeyutl -sign -rawin -inkey .\registry-key.pem -in .\index.json -out .\index.sig.bin
if ($LASTEXITCODE -ne 0) { throw 'Could not sign registry index' }
[Convert]::ToBase64String([IO.File]::ReadAllBytes((Resolve-Path .\index.sig.bin).Path)) |
    Set-Content -Encoding ascii .\index.json.sig
```

Upload the binary archive, the exact signed index and `index.json.sig` to your static host. Verify the listing and install a pinned release in a separate test agent directory before changing the latest index.
