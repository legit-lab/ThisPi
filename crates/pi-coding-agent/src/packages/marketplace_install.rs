//! Marketplace installs: download and check binaries, write the generated package, and
//! prune cached binaries that no installed package uses.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::archive::extract_marketplace_archive;
use super::marketplace::{MARKETPLACE_PACKAGE_SCOPE, Marketplace, MarketplaceState, remove_path};
use super::marketplace_index::{
    MarketplaceEntry, MarketplaceIndex, download_limited, host_target, is_sha256, is_windows_target, sha256_hex,
};
use super::plugin_manifest;
use super::source::ArchiveFormat;

mod cache;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) const MANAGED_KEY: &str = "piMarketplaceManaged";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ManagedMetadata {
    executable_sha256: String,
    pub permissions: BTreeSet<String>,
}

impl ManagedMetadata {
    pub(super) fn verify(&self, binary: &Path) -> anyhow::Result<()> {
        plugin_manifest::validate_permissions(&self.permissions)?;
        if !is_sha256(&self.executable_sha256)
            || !cache::executable_digest(binary)?.eq_ignore_ascii_case(&self.executable_sha256)
        {
            bail!("Marketplace executable SHA-256 does not match the installed signed metadata");
        }
        Ok(())
    }
}

fn unique_suffix() -> String {
    format!("{}-{}", std::process::id(), STAGING_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// A checked binary in a staging directory that is deleted on drop.
struct Staged {
    dir: PathBuf,
    file: PathBuf,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = remove_path(&self.dir);
    }
}

fn real_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter(|entry| std::fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

impl Marketplace {
    pub(crate) fn lock(&self) -> anyhow::Result<super::marketplace_lock::InstallLock> {
        super::marketplace_lock::acquire(&self.root(), super::marketplace_lock::LOCK_TIMEOUT)
    }

    pub(crate) async fn install_from_index(
        &self,
        index: &MarketplaceIndex,
        name: &str,
        pinned: bool,
        expected: Option<MarketplaceState>,
    ) -> anyhow::Result<PathBuf> {
        let Some(entry) = index.entry(name) else {
            bail!("Marketplace release {} has no extension named {name}", index.tag);
        };
        let Some(target) = host_target() else {
            bail!("Marketplace extensions do not support {}-{}", std::env::consts::OS, std::env::consts::ARCH);
        };
        if !entry.platforms.iter().any(|platform| platform == target) {
            bail!("Marketplace extension {name} does not support {target}");
        }
        let Some(asset) = index.asset(entry, target) else {
            bail!("Marketplace release {} has no {} binary for {target}", index.tag, entry.binary);
        };
        let mut entry = entry.clone();
        let managed = match entry.permissions.take() {
            Some(permissions) => Some(ManagedMetadata {
                executable_sha256: asset
                    .executable_sha256
                    .as_deref()
                    .context("Missing signed executable SHA-256")?
                    .to_ascii_lowercase(),
                permissions,
            }),
            None => None,
        };
        let state = MarketplaceState {
            name: name.to_string(),
            tag: index.tag.clone(),
            pinned,
            target: target.to_string(),
            binary: entry.binary.clone(),
            sha256: asset.sha256.to_ascii_lowercase(),
            version: entry.version.clone(),
            signer_fingerprint: self.signer_fingerprint()?.map(str::to_owned),
        };
        let marketplace = self.clone();
        let (state, entry, managed, expected, cached) = tokio::task::spawn_blocking(move || {
            let cached = marketplace.commit(&state, &entry, managed.as_ref(), None, expected.as_ref())?;
            anyhow::Ok((state, entry, managed, expected, cached))
        })
        .await??;
        if let Some(path) = cached {
            return Ok(path);
        }
        let url = index.asset_url(asset)?;
        let bytes = download_limited(&self.http, url.as_str(), asset.size).await?;
        if bytes.len() as u64 != asset.size {
            bail!("Binary {url} has {} bytes, but the index lists {}", bytes.len(), asset.size);
        }
        let marketplace = self.clone();
        tokio::task::spawn_blocking(move || {
            if sha256_hex(&bytes) != state.sha256 {
                bail!("Binary {url} has a SHA-256 that does not match the index. Do not use this download.");
            }
            let staged = marketplace.stage_binary(&bytes, &state, &url)?;
            marketplace
                .commit(&state, &entry, managed.as_ref(), Some(staged), expected.as_ref())?
                .context("Could not place the marketplace binary")
        })
        .await?
    }

    /// Place the binary and write the package. `None` means the binary must be downloaded first.
    fn commit(
        &self,
        state: &MarketplaceState,
        entry: &MarketplaceEntry,
        managed: Option<&ManagedMetadata>,
        staged: Option<Staged>,
        expected: Option<&MarketplaceState>,
    ) -> anyhow::Result<Option<PathBuf>> {
        let _lock = self.lock()?;
        let path = self.package_path(&state.name)?;
        let installed = self.read_state(&state.name)?;
        if let Some(installed) = &installed {
            self.require_same_signer(installed)?;
            if managed.is_none()
                && super::manifest::read_package_json(&path.join("package.json"))
                    .is_some_and(|package| package.get(MANAGED_KEY).is_some())
            {
                bail!("Marketplace release cannot replace managed package {} with a legacy entry", state.name);
            }
        }
        if expected.is_some() && installed.as_ref() != expected {
            bail!("Marketplace installation changed while updating {}. Retry the update.", state.name);
        }
        let binary = self.binary_path(state);
        let executable_sha = managed.map(|metadata| metadata.executable_sha256.as_str());
        match staged {
            _ if cache::is_cached(&binary, &state.sha256, executable_sha) => {}
            Some(staged) => cache::place_binary(&staged.file, &binary, &state.sha256, executable_sha)?,
            None => return Ok(None),
        }
        write_package(&path, entry, state, &binary, managed)?;
        self.prune_binaries();
        Ok(Some(path))
    }

    fn stage_binary(&self, bytes: &[u8], state: &MarketplaceState, url: &url::Url) -> anyhow::Result<Staged> {
        let binary = self.binary_path(state);
        let parent = binary.parent().context("Marketplace binary path has no parent")?;
        std::fs::create_dir_all(parent)?;
        let dir = parent.join(format!(".staging-{}-{}", state.binary, unique_suffix()));
        let staged = Staged { file: dir.join(binary.file_name().unwrap_or_default()), dir };
        let format = if is_windows_target(&state.target) { ArchiveFormat::Zip } else { ArchiveFormat::TarGz };
        extract_marketplace_archive(bytes, format, &staged.dir)?;
        if !std::fs::symlink_metadata(&staged.file).is_ok_and(|meta| meta.is_file()) {
            bail!("Archive {url} has no {} file", staged.file.file_name().unwrap_or_default().to_string_lossy());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged.file, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(staged)
    }

    /// Binaries named by every package state; any state that cannot be read is an error.
    fn referenced_binaries(&self) -> anyhow::Result<HashSet<PathBuf>> {
        let entries = match std::fs::read_dir(self.root().join("packages")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
            Err(error) => return Err(error.into()),
        };
        let mut referenced = HashSet::new();
        for entry in entries {
            let name = entry?.file_name().into_string().map_err(|_| anyhow::anyhow!("Package name is not UTF-8"))?;
            if name.starts_with('.') {
                continue;
            }
            if let Some(state) = self.read_state(&name)? {
                referenced.insert(self.binary_path(&state));
            }
        }
        Ok(referenced)
    }

    /// Delete cached binaries and markers that no installed package references.
    pub(crate) fn prune_binaries(&self) {
        let Ok(referenced) = self.referenced_binaries() else { return };
        for tag_dir in real_dirs(&self.bin_root()) {
            for target_dir in real_dirs(&tag_dir) {
                let Ok(entries) = std::fs::read_dir(&target_dir) else { continue };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    let owner = name.strip_suffix(".sha256").map(|binary| target_dir.join(binary));
                    if !referenced.contains(&path) && !owner.is_some_and(|owner| referenced.contains(&owner)) {
                        let _ = remove_path(&path);
                    }
                }
                let _ = std::fs::remove_dir(&target_dir);
            }
            let _ = std::fs::remove_dir(&tag_dir);
        }
    }
}

fn write_package(
    path: &Path,
    entry: &MarketplaceEntry,
    state: &MarketplaceState,
    binary: &Path,
    managed: Option<&ManagedMetadata>,
) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir()) {
        remove_path(path)?;
    }
    std::fs::create_dir_all(path)?;
    let mut manifest = json!({
        "name": format!("{MARKETPLACE_PACKAGE_SCOPE}/{}", state.name),
        "version": state.version,
        "description": entry.description,
        "pi": { "native": [{ "command": binary.to_string_lossy(), "args": entry.args, "env": {} }] },
        "piMarketplace": state,
    });
    if let Some(managed) = managed {
        manifest[MANAGED_KEY] = serde_json::to_value(managed)?;
    }
    let temp = path.join(format!(".package.json.{}", unique_suffix()));
    std::fs::write(&temp, serde_json::to_string_pretty(&manifest)?)?;
    std::fs::rename(&temp, path.join("package.json")).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })?;
    Ok(())
}
