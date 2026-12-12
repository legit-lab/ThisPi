# Extension security

Native plugins run with the operating-system rights of the ThisPi user. The process boundary contains protocol failures and crashes. It does not restrict files, the network, native API calls or processes created by the binary itself. Review the publisher, source and package before installing. `plugin install` and `plugin update` require `--trust`. For local bundles, SHA-256 checks the executable against the manifest. A local checksum gives integrity, while a verified registry signature authenticates the signed index.

Managed archive admission accepts a regular manifest and a single bounded executable at its declared content-addressed path. The CLI checks platform, manifest schema, protocol, SDK compatibility, minimum host version, dependencies and declarations without running the executable. Local updates accept a strictly newer version and stage the executable before switching the manifest. The host rechecks the executable hash and containment before launch. Old binaries can remain until removal so a running Windows process does not block a version switch.

## Managed host permissions

| Permission | Host effect |
| --- | --- |
| `session` | Enables session, context and `event.context` calls. |
| `settings` | Enables reads and writes of `pi-plugin-<id>`. Project writes still require the project's trust. |
| `providerCredentials` | Enables provider registration, provider authentication access and provider header events. Treat it as secret access. |
| `network` | Enables host `llm.complete`. The host resolves credentials for that request. |
| `mcp` | Enables calls to tools of connected MCP servers. |
| `subprocess` | Enables host `exec`. Native also filters the launched command's environment. |
| `workspaceRead`, `workspaceWrite` | Describe intended filesystem access for review. |

Native children and Compatibility's managed children inherit path, locale, temporary directory and Windows system variables, plus `PI_EXT_LOG` for the SDK stderr log level. Native requires an explicit `providerCredentials` grant for provider registration, provider credential methods, usage and header events. A child can unregister its own provider and virtual model registrations. The host still passes model, session and event payloads through registered handlers. Native bounds host `exec` output and uses a filtered environment. A trusted executable can access ambient user files and start its own programs. `pi.call` is unavailable to managed packages. Compatibility preserves the legacy trusted extension API. [Credential reachability and dependency advisories](SECURITY.md)

## Resource limits

The native bridge limits an RPC line to 8 MiB and accepts at most 32 outstanding requests per direction plus a shutdown slot. Child stderr lines over 64 KiB are discarded. The bridge limits queued writes, uses a 10-second handshake and attempts a 2-second shutdown before the exit notification and force-stop window. Managed tools and commands have five-minute deadlines. Most managed events have a 30-second deadline. A managed plugin can hold up to 128 event bus subscriptions. Reload restarts a failed extension. CPU, memory and descendant processes remain the operating system's responsibility.

## Inherited boundaries

An initially empty project has no implicit permission to load executable resources added later. Reload uses saved trust or the global `always` policy rather than approving the project. An explicit startup trust decision still applies to that session.

Schema-1 marketplace installations share a cached installation by name across scopes. The signature binds the compressed asset digest. For managed entries it also binds the executable digest and permissions, which are copied to the generated package in the trusted local agent directory. Launch checks the executable against that stored digest, not a new registry signature. Protect the local agent directory: this does not defend against someone able to rewrite both the package metadata and executable.

The Native profile accepts direct package commands with ELF, Mach-O or PE headers and rejects script files (including shebang scripts) and known JavaScript runtime names, including when a symlink points to one. These are format and name checks, not a sandbox or a guarantee about what a renamed binary or native wrapper will do. Compatibility still permits legacy script-backed extensions.
