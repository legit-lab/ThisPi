//! The versioned Rust plugin declaration inside the existing Pi package manifest.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use semver::Version;
use serde::{Deserialize, Serialize};

use super::manifest::native_program;
use super::marketplace_index::{SUPPORTED_PROTOCOL_VERSION, sha256_hex, validate_name};

pub(super) const SDK_VERSION: &str = "0.5.28";
pub(super) const MANIFEST_LIMIT: u64 = 64 * 1024;
pub(super) const BINARY_LIMIT: u64 = 128 * 1024 * 1024;
const CAPABILITIES: &[&str] =
    &["tools", "commands", "providers", "models", "events", "hooks", "backgroundTasks", "subagents", "mcp"];
const PERMISSIONS: &[&str] =
    &["workspaceRead", "workspaceWrite", "network", "subprocess", "session", "settings", "mcp", "providerCredentials"];

pub(super) fn validate_permissions(permissions: &BTreeSet<String>) -> anyhow::Result<()> {
    for permission in permissions {
        if !PERMISSIONS.contains(&permission.as_str()) {
            bail!("Unknown plugin permission {permission:?}");
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PluginManifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub dependencies: BTreeSet<String>,
    pub pi: PluginPackage,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PluginPackage {
    pub native: [PluginEntry; 1],
    pub plugin: PluginMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog_path: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PluginEntry {
    pub command: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PluginMetadata {
    pub schema_version: u32,
    pub protocol_version: u64,
    pub sdk_version: String,
    pub min_pi_version: String,
    pub capabilities: BTreeSet<String>,
    pub permissions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

pub(super) fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub(super) fn validate_id(id: &str) -> anyhow::Result<()> {
    validate_name("plugin ID", id)?;
    if !id.starts_with(|c: char| c.is_ascii_lowercase())
        || id.contains('.')
        || matches!(id, "con" | "nul" | "prn" | "aux")
        || ["com", "lpt"].iter().any(|prefix| {
            id.strip_prefix(prefix)
                .is_some_and(|suffix| suffix.len() == 1 && suffix.starts_with(|c: char| c.is_ascii_digit()))
        })
    {
        bail!("Invalid plugin ID {id:?}. Use a letter followed by lowercase letters, digits, '-' or '_'.");
    }
    Ok(())
}

pub(super) fn read_limited(path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("Reading {}", path.display()))?;
    if !meta.is_file() || meta.len() > limit {
        bail!("Expected a regular file of at most {limit} bytes at {}", path.display());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("{} exceeds {limit} bytes", path.display());
    }
    Ok(bytes)
}

impl PluginManifest {
    pub(super) fn encoded(&self) -> anyhow::Result<Vec<u8>> {
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            bail!("Packaged plugin manifest exceeds {MANIFEST_LIMIT} bytes");
        }
        Ok(bytes)
    }

    pub(super) fn read(root: &Path) -> anyhow::Result<Self> {
        let path = root.join("package.json");
        let bytes = read_limited(&path, MANIFEST_LIMIT)?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        let manifest: Self =
            serde_json::from_slice(bytes).with_context(|| format!("Invalid plugin manifest {}", path.display()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub(super) fn validate(&self) -> anyhow::Result<()> {
        validate_id(&self.name)?;
        Version::parse(&self.version).context("Invalid plugin version")?;
        for (key, text) in [("description", &self.description), ("author", &self.author), ("license", &self.license)] {
            if text.trim().is_empty() || text.len() > 1024 || text.chars().any(char::is_control) {
                bail!("Plugin {key} must contain 1–1024 bytes of printable text");
            }
        }
        for link in [&self.repository, &self.homepage].into_iter().flatten() {
            let url = url::Url::parse(link).context("Invalid plugin repository or documentation URL")?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                bail!("Plugin repository and documentation links must use HTTPS without credentials");
            }
        }
        if !self.dependencies.is_empty() {
            bail!("Runtime plugin dependencies are unsupported. Use Cargo dependencies at build time.");
        }
        let meta = &self.pi.plugin;
        if meta.schema_version != 1 || meta.protocol_version != SUPPORTED_PROTOCOL_VERSION {
            bail!("Unsupported plugin manifest schema {} or protocol {}", meta.schema_version, meta.protocol_version);
        }
        let sdk = Version::parse(SDK_VERSION)?;
        let declared_sdk = Version::parse(&meta.sdk_version).context("Invalid plugin SDK version")?;
        if declared_sdk.major != sdk.major || declared_sdk.minor != sdk.minor || !declared_sdk.pre.is_empty() {
            bail!("SDK {} is outside the supported {}.{}.x line", meta.sdk_version, sdk.major, sdk.minor);
        }
        if Version::parse(&meta.min_pi_version).context("Invalid minimum ThisPi version")?
            > Version::parse(crate::platform::VERSION)?
        {
            bail!("Plugin requires ThisPi {} or later", meta.min_pi_version);
        }
        for capability in &meta.capabilities {
            if !CAPABILITIES.contains(&capability.as_str()) {
                bail!("Unknown plugin capability {capability:?}");
            }
        }
        validate_permissions(&meta.permissions)?;
        match (&meta.platform, &meta.sha256) {
            (None, None) => (),
            (Some(target), Some(hash)) if target == &platform() && valid_sha256(hash) => (),
            _ => bail!("Plugin package needs a valid SHA-256 for the host platform ({})", platform()),
        }
        let expected = match &meta.sha256 {
            Some(hash) => format!("bin/{hash}/{}", self.name),
            None => format!("bin/{}", self.name),
        };
        if self.pi.native[0].command != expected {
            bail!("Plugin entry point must be {expected:?}");
        }
        Ok(())
    }

    pub(super) fn seal(&mut self, binary: &[u8]) {
        let sha256 = sha256_hex(binary);
        self.pi.native[0].command = format!("bin/{sha256}/{}", self.name);
        self.pi.plugin.sha256 = Some(sha256);
        self.pi.plugin.platform = Some(platform());
    }

    pub(super) fn binary_path(&self, root: &Path) -> PathBuf {
        native_program(root, &self.pi.native[0].command)
    }

    pub(super) fn verified_binary(&self, root: &Path) -> anyhow::Result<Vec<u8>> {
        let expected = self.pi.plugin.sha256.as_deref().context("Plugin has no packaged executable checksum")?;
        let path = self.binary_path(root);
        if !path.canonicalize()?.starts_with(root.canonicalize()?) {
            bail!("Plugin entry point resolves outside its package");
        }
        let bytes = read_limited(&path, BINARY_LIMIT)?;
        if bytes.is_empty() || sha256_hex(&bytes) != expected {
            bail!("Plugin executable SHA-256 mismatch at {}", path.display());
        }
        Ok(bytes)
    }
}

pub(super) fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
