//! Marketplace extensions from signed releases, installed as
//! generated `pi.native` packages that share binaries under `<agentDir>/marketplace/bin`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

pub use super::marketplace_index::{
    BinaryAsset, MARKETPLACE_TARGETS, MarketplaceEntry, MarketplaceIndex, SUPPORTED_PROTOCOL_VERSION,
    SUPPORTED_SCHEMA_VERSION, host_target, validate_name, validate_tag,
};
use super::marketplace_index::{
    MAX_INDEX_BYTES, MAX_SIGNATURE_BYTES, download_limited, is_sha256, is_windows_target, parse_index, sha256_hex,
    validate_download_url, validate_target, verify_signature,
};

/// Base64 of the raw Ed25519 public key used by legacy installs and mirrors.
pub const MARKETPLACE_PUBLIC_KEY: &str = "G33uzqR2bwGJyZD3qnY4BNThlZzwyntF+DWRTMQYBBo=";
/// GitHub release base for the legacy marketplace when selected explicitly.
pub const LEGACY_MARKETPLACE_URL: &str = "https://github.com/yannelli/pi-rust-extensions/releases";
pub const MARKETPLACE_URL_ENV: &str = "PI_MARKETPLACE_URL";
pub const MARKETPLACE_PUBLIC_KEY_ENV: &str = "PI_MARKETPLACE_PUBLIC_KEY";
pub const MARKETPLACE_PACKAGE_SCOPE: &str = "@pi-rust-extensions";

/// Install state kept in the generated `package.json` under `piMarketplace`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarketplaceState {
    pub name: String,
    pub tag: String,
    pub pinned: bool,
    pub target: String,
    pub binary: String,
    pub sha256: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_fingerprint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPackage {
    pub name: String,
    pub tag: String,
    pub version: String,
    /// Installed from `marketplace:<name>@<tag>`; updates skip it.
    pub pinned: bool,
    pub target: String,
    pub binary_path: PathBuf,
    /// The package directory that holds the generated `package.json`.
    pub path: PathBuf,
}

/// A verified index joined with the local install state.
#[derive(Clone, Debug)]
pub struct MarketplaceCatalog {
    pub index: MarketplaceIndex,
    pub installed: Vec<InstalledPackage>,
    pub target: Option<&'static str>,
}

impl MarketplaceCatalog {
    pub fn installed(&self, name: &str) -> Option<&InstalledPackage> {
        self.installed.iter().find(|package| package.name == name)
    }
}

#[derive(Clone)]
pub struct Marketplace {
    pub(crate) agent_dir: PathBuf,
    pub(crate) http: reqwest::Client,
    pub(crate) offline: bool,
    registry: Arc<anyhow::Result<Option<MarketplaceRegistry>>>,
}

struct MarketplaceRegistry {
    base_url: String,
    public_key: [u8; 32],
    signer_fingerprint: Option<String>,
}

impl MarketplaceRegistry {
    fn from_env() -> anyhow::Result<Option<Self>> {
        let url = registry_env(MARKETPLACE_URL_ENV)?;
        let key = registry_env(MARKETPLACE_PUBLIC_KEY_ENV)?;
        Self::from_settings(url.as_deref(), key.as_deref())
    }

    fn from_settings(url: Option<&str>, key: Option<&str>) -> anyhow::Result<Option<Self>> {
        let Some(value) = url else {
            if key.is_some() {
                bail!("{MARKETPLACE_PUBLIC_KEY_ENV} requires {MARKETPLACE_URL_ENV}");
            }
            return Ok(None);
        };
        let authority = value.split_once("://").and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
        if !authority.is_some_and(|host| !host.is_empty() && !host.contains('@'))
            || value.contains('\\')
            || value.chars().any(|character| character.is_whitespace() || character.is_control())
        {
            bail!("{MARKETPLACE_URL_ENV} must be an absolute URL without credentials");
        }
        let parsed = url::Url::parse(value).with_context(|| format!("{MARKETPLACE_URL_ENV} is not a valid URL"))?;
        validate_download_url(&parsed).with_context(|| format!("Invalid {MARKETPLACE_URL_ENV}"))?;
        if parsed.scheme() == "http" {
            let host = authority.unwrap_or_default();
            let address =
                if let Some(host) = host.strip_prefix('[') { host.split(']').next() } else { host.split(':').next() };
            if !address.and_then(|address| address.parse::<std::net::IpAddr>().ok()).is_some_and(|ip| ip.is_loopback())
            {
                bail!("{MARKETPLACE_URL_ENV} requires a literal loopback IP address for HTTP");
            }
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            bail!("{MARKETPLACE_URL_ENV} must not contain a query or fragment");
        }
        let base_url = parsed.as_str().trim_end_matches('/').to_string();
        let legacy_key = decode_public_key(MARKETPLACE_PUBLIC_KEY).context("The legacy marketplace key is invalid")?;
        let public_key = match key {
            Some(key) => decode_public_key(key).with_context(|| format!("Invalid {MARKETPLACE_PUBLIC_KEY_ENV}"))?,
            None => legacy_key,
        };
        Ok(Some(Self {
            base_url,
            public_key,
            signer_fingerprint: (public_key != legacy_key).then(|| sha256_hex(&public_key)),
        }))
    }

    fn index_url(&self, tag: Option<&str>) -> String {
        let base = self.base_url.as_str();
        match (tag, base == LEGACY_MARKETPLACE_URL) {
            (Some(tag), true) => format!("{base}/download/{tag}/index.json"),
            (None, true) => format!("{base}/latest/download/index.json"),
            (Some(tag), false) => format!("{base}/{tag}/index.json"),
            (None, false) => format!("{base}/index.json"),
        }
    }
}

fn registry_env(name: &str) -> anyhow::Result<Option<String>> {
    let value = pi_ai::env::process_env_value(name);
    if value.is_none() && std::env::var_os(name).is_some() {
        bail!("{name} must be valid Unicode");
    }
    Ok(value)
}

fn decode_public_key(key: &str) -> anyhow::Result<[u8; 32]> {
    base64::engine::general_purpose::STANDARD
        .decode(key)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .context("Expected a base64-encoded raw 32-byte Ed25519 public key")
}

impl Marketplace {
    /// `PI_MARKETPLACE_URL` enables downloads. The Ed25519 key may also be configured.
    /// Provide a client with redirects disabled so each redirect can be checked before following it.
    pub fn new(agent_dir: PathBuf, http: reqwest::Client, offline: bool) -> Self {
        Self {
            agent_dir: crate::resources::paths::absolute(&agent_dir),
            http,
            offline,
            registry: Arc::new(MarketplaceRegistry::from_env()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_registry_settings(mut self, url: Option<&str>, key: Option<&str>) -> Self {
        self.registry = Arc::new(MarketplaceRegistry::from_settings(url, key));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_public_key(self, key: [u8; 32]) -> Self {
        let key = base64::engine::general_purpose::STANDARD.encode(key);
        self.with_registry_settings(Some(LEGACY_MARKETPLACE_URL), Some(&key))
    }

    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, url: &str) -> Self {
        self.registry = Arc::new(self.configured_registry().and_then(|registry| {
            let key = registry.map(|registry| base64::engine::general_purpose::STANDARD.encode(registry.public_key));
            MarketplaceRegistry::from_settings(Some(url), key.as_deref())
        }));
        self
    }

    fn configured_registry(&self) -> anyhow::Result<Option<&MarketplaceRegistry>> {
        self.registry.as_ref().as_ref().map(Option::as_ref).map_err(|error| anyhow!("{error:#}"))
    }

    fn registry(&self) -> anyhow::Result<&MarketplaceRegistry> {
        self.configured_registry()?.with_context(|| {
            format!("No marketplace registry configured. Set {MARKETPLACE_URL_ENV} to a trusted registry.")
        })
    }

    pub(crate) fn signer_fingerprint(&self) -> anyhow::Result<Option<&str>> {
        Ok(self.registry()?.signer_fingerprint.as_deref())
    }

    pub(crate) fn require_same_signer(&self, state: &MarketplaceState) -> anyhow::Result<()> {
        if state.signer_fingerprint.as_deref() != self.signer_fingerprint()? {
            bail!("Marketplace signer for {} differs from the installed signer", state.name);
        }
        Ok(())
    }

    pub(crate) fn root(&self) -> PathBuf {
        self.agent_dir.join("marketplace")
    }

    pub(crate) fn bin_root(&self) -> PathBuf {
        self.root().join("bin")
    }

    pub(crate) fn binary_path(&self, state: &MarketplaceState) -> PathBuf {
        let file =
            if is_windows_target(&state.target) { format!("{}.exe", state.binary) } else { state.binary.clone() };
        let release_dir = state.signer_fingerprint.as_ref().map_or_else(
            || self.bin_root().join(&state.tag),
            |signer| self.bin_root().join(format!("{signer}-{}", state.sha256)),
        );
        release_dir.join(&state.target).join(file)
    }

    /// The URL of `index.json` for `tag`, or for the latest release. Empty without a valid registry.
    pub fn index_url(&self, tag: Option<&str>) -> String {
        self.registry().map(|registry| registry.index_url(tag)).unwrap_or_default()
    }

    /// Download, verify, and check the index of `tag`, or of the latest release.
    pub async fn fetch_index(&self, tag: Option<&str>) -> anyhow::Result<MarketplaceIndex> {
        if self.offline {
            bail!("Cannot reach the marketplace in offline mode");
        }
        if let Some(tag) = tag {
            validate_tag(tag)?;
        }
        let registry = self.registry()?;
        let url = registry.index_url(tag);
        let body = download_limited(&self.http, &url, MAX_INDEX_BYTES).await?;
        let signature = download_limited(&self.http, &format!("{url}.sig"), MAX_SIGNATURE_BYTES).await?;
        verify_signature(&registry.public_key, &body, &signature)?;
        parse_index(&body, &url, tag)
    }

    /// The verified index of `tag` (or the latest release) with the local install state.
    pub async fn browse(&self, tag: Option<&str>) -> anyhow::Result<MarketplaceCatalog> {
        let index = self.fetch_index(tag).await?;
        Ok(MarketplaceCatalog { index, installed: self.installed()?, target: host_target() })
    }

    /// `<agentDir>/marketplace/packages/<name>`, whether or not it is installed.
    pub fn package_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        validate_name("extension", name)?;
        Ok(self.root().join("packages").join(name))
    }

    pub(crate) fn read_state(&self, name: &str) -> anyhow::Result<Option<MarketplaceState>> {
        let manifest = self.package_path(name)?.join("package.json");
        let text = match std::fs::read_to_string(&manifest) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("Could not read {}", manifest.display())),
        };
        let value: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("Could not read {}", manifest.display()))?;
        let Some(state) = value.get("piMarketplace") else { return Ok(None) };
        let state: MarketplaceState = serde_json::from_value(state.clone())
            .with_context(|| format!("Marketplace state in {} is not valid", manifest.display()))?;
        if state.name != name {
            bail!("Marketplace state in {} names {}", manifest.display(), state.name);
        }
        validate_tag(&state.tag)?;
        validate_target(&state.target)?;
        validate_name("binary", &state.binary)?;
        if state.signer_fingerprint.as_deref().is_some_and(|hash| !is_sha256(hash) || !is_sha256(&state.sha256)) {
            bail!("Marketplace state in {} has an invalid signer or asset hash", manifest.display());
        }
        Ok(Some(state))
    }

    pub(crate) fn to_installed(&self, state: MarketplaceState) -> anyhow::Result<InstalledPackage> {
        Ok(InstalledPackage {
            path: self.package_path(&state.name)?,
            binary_path: self.binary_path(&state),
            name: state.name,
            tag: state.tag,
            version: state.version,
            pinned: state.pinned,
            target: state.target,
        })
    }

    /// The installed package, or `None` when its manifest or binary is missing.
    pub fn installed_package(&self, name: &str) -> anyhow::Result<Option<InstalledPackage>> {
        let Some(state) = self.read_state(name)? else { return Ok(None) };
        let package = self.to_installed(state)?;
        let complete = std::fs::symlink_metadata(&package.binary_path).is_ok_and(|meta| meta.is_file());
        Ok(complete.then_some(package))
    }

    pub fn installed_tag(&self, name: &str) -> anyhow::Result<Option<String>> {
        Ok(self.installed_package(name)?.map(|package| package.tag))
    }

    /// Installed marketplace packages, sorted by name. Entries that are not valid are skipped.
    pub fn installed(&self) -> anyhow::Result<Vec<InstalledPackage>> {
        let Ok(entries) = std::fs::read_dir(self.root().join("packages")) else { return Ok(Vec::new()) };
        let mut packages: Vec<InstalledPackage> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter_map(|name| self.installed_package(&name).ok().flatten())
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(packages)
    }

    /// Install `name` from `tag` (pinned) or from the latest release.
    pub async fn install(&self, name: &str, tag: Option<&str>) -> anyhow::Result<PathBuf> {
        validate_name("extension", name)?;
        let index = self.fetch_index(tag).await?;
        self.install_from_index(&index, name, tag.is_some(), None).await
    }

    /// Move an unpinned package to a newer latest release. Offline mode and an older latest
    /// release are errors; pinned packages keep the installed release.
    pub async fn update(&self, name: &str) -> anyhow::Result<UpdateOutcome> {
        let Some(state) = self.read_state(name)? else {
            bail!("Marketplace extension {name} is not installed");
        };
        let path = self.package_path(name)?;
        if self.offline {
            bail!("Cannot update marketplace extension {name} in offline mode");
        }
        if state.pinned {
            return Ok(UpdateOutcome::Pinned { tag: state.tag, path });
        }
        self.require_same_signer(&state)?;
        let index = self.fetch_index(None).await?;
        match compare_tags(&index.tag, &state.tag) {
            Some(std::cmp::Ordering::Greater) => {
                Ok(UpdateOutcome::Updated(self.install_from_index(&index, name, false, Some(state)).await?))
            }
            Some(std::cmp::Ordering::Less) => bail!(
                "Marketplace release {} is older than the installed {} of {name}; the update was refused",
                index.tag,
                state.tag
            ),
            _ => Ok(UpdateOutcome::UpToDate(path)),
        }
    }

    /// True when an unpinned installed package has a newer release.
    pub async fn has_update(&self, name: &str) -> anyhow::Result<bool> {
        let Some(state) = self.read_state(name)? else { return Ok(false) };
        if state.pinned || self.offline || self.configured_registry()?.is_none() {
            return Ok(false);
        }
        self.require_same_signer(&state)?;
        let index = self.fetch_index(None).await?;
        let available = index.entry(name).is_some_and(|entry| {
            entry.platforms.contains(&state.target) && index.asset(entry, &state.target).is_some()
        });
        Ok(available && is_newer_tag(&index.tag, &state.tag))
    }

    /// Delete the package directory and the binaries that no other package uses.
    pub fn remove(&self, name: &str) -> anyhow::Result<()> {
        let path = self.package_path(name)?;
        let _lock = self.lock()?;
        remove_path(&path)?;
        self.prune_binaries();
        Ok(())
    }
}

/// The result of [`Marketplace::update`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated(PathBuf),
    UpToDate(PathBuf),
    Pinned { tag: String, path: PathBuf },
}

fn tag_version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// Release tags compared as semver without the leading `v`; `None` when either does not parse.
pub fn compare_tags(tag: &str, installed: &str) -> Option<std::cmp::Ordering> {
    Some(tag_version(tag)?.cmp(&tag_version(installed)?))
}

pub fn is_newer_tag(tag: &str, installed: &str) -> bool {
    compare_tags(tag, installed) == Some(std::cmp::Ordering::Greater)
}

/// Remove a file, symlink, or directory without following symlinks.
pub(crate) fn remove_path(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
