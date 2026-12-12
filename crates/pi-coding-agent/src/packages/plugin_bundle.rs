use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use super::manifest::{contained_package_file, resolve_package_changelog_path};
use super::marketplace_index::sha256_hex;
use super::plugin_manifest::{BINARY_LIMIT, MANIFEST_LIMIT, PluginManifest, platform, read_limited};

const CHANGELOG_LIMIT: u64 = 2 * 1024 * 1024;
const ARCHIVE_LIMIT: u64 = BINARY_LIMIT + MANIFEST_LIMIT + CHANGELOG_LIMIT + 1024 * 1024;

pub(super) struct PluginBundle {
    pub manifest: PluginManifest,
    binary: Vec<u8>,
    changelog: Option<Vec<u8>>,
}

impl PluginBundle {
    pub fn from_binary(mut manifest: PluginManifest, root: &Path, path: &Path) -> anyhow::Result<Self> {
        ensure!(manifest.pi.plugin.sha256.is_none(), "Expected a source manifest for an explicit binary");
        let binary = read_limited(path, BINARY_LIMIT)?;
        ensure!(!binary.is_empty(), "Plugin executable is empty: {}", path.display());
        manifest.seal(&binary);
        Self::with_changelog(manifest, root, binary)
    }

    pub fn from_directory(manifest: PluginManifest, root: &Path) -> anyhow::Result<Self> {
        let binary = manifest.verified_binary(root)?;
        Self::with_changelog(manifest, root, binary)
    }

    fn with_changelog(mut manifest: PluginManifest, root: &Path, binary: Vec<u8>) -> anyhow::Result<Self> {
        let path = resolve_package_changelog_path(root, manifest.pi.changelog_path.as_deref());
        let changelog = match path.and_then(|path| contained_package_file(root, &path)) {
            Some(path) => Some(read_limited(&path, CHANGELOG_LIMIT)?),
            None => None,
        };
        if let Some(bytes) = &changelog {
            manifest.pi.changelog_path = Some(changelog_name(bytes));
        }
        Ok(Self { manifest, binary, changelog })
    }

    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let bytes = read_limited(path, ARCHIVE_LIMIT)?;
        let inflated = flate2::read::GzDecoder::new(bytes.as_slice()).take(ARCHIVE_LIMIT);
        let mut archive = tar::Archive::new(inflated);
        let mut entries = archive.entries()?;
        let mut first = entries.next().context("Plugin archive has no manifest")??;
        ensure!(
            first.path_bytes() == b"package.json".as_slice() && first.header().entry_type().is_file(),
            "Plugin archive must start with a regular package.json"
        );
        ensure!(first.size() <= MANIFEST_LIMIT, "Plugin manifest exceeds {MANIFEST_LIMIT} bytes");
        let mut bytes = Vec::new();
        first.read_to_end(&mut bytes)?;
        let manifest: PluginManifest = serde_json::from_slice(&bytes).context("Invalid plugin manifest")?;
        manifest.validate()?;
        let hash = manifest.pi.plugin.sha256.as_deref().context("Plugin archive has no executable SHA-256")?;
        let mut entry = entries.next().context("Plugin archive has no executable")??;
        let expected = manifest.binary_path(Path::new(""));
        ensure!(
            entry.path()?.as_ref() == expected && entry.header().entry_type().is_file(),
            "Unexpected plugin archive entry"
        );
        ensure!(entry.size() > 0 && entry.size() <= BINARY_LIMIT, "Invalid plugin executable size");
        let mut binary = Vec::new();
        entry.read_to_end(&mut binary)?;
        ensure!(sha256_hex(&binary) == hash, "Plugin executable SHA-256 mismatch");
        let changelog = if let Some(entry) = entries.next() {
            let mut entry = entry?;
            ensure!(entry.header().entry_type().is_file(), "Expected a regular plugin changelog");
            ensure!(entry.size() <= CHANGELOG_LIMIT, "Plugin changelog exceeds {CHANGELOG_LIMIT} bytes");
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            let name = changelog_name(&bytes);
            ensure!(
                manifest.pi.changelog_path.as_deref() == Some(name.as_str())
                    && entry.path()?.as_ref() == Path::new(&name),
                "Unexpected plugin archive entry"
            );
            Some(bytes)
        } else {
            None
        };
        ensure!(entries.next().is_none(), "Plugin archive contains unexpected additional entries");
        Ok(Self { manifest, binary, changelog })
    }

    pub fn package(&self, directory: &Path) -> anyhow::Result<PathBuf> {
        let manifest = self.manifest.encoded()?;
        let output = directory.join(format!("{}-{}-{}.tar.gz", self.manifest.name, self.manifest.version, platform()));
        staged_file(&output, |file| {
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            append(&mut archive, Path::new("package.json"), &manifest, 0o644)?;
            append(&mut archive, &self.manifest.binary_path(Path::new("")), &self.binary, 0o755)?;
            if let Some(changelog) = &self.changelog {
                append(&mut archive, Path::new(&changelog_name(changelog)), changelog, 0o644)?;
            }
            archive.into_inner()?.finish()?.sync_all()?;
            Ok(())
        })?;
        Ok(output)
    }

    pub fn install(&self, directory: &Path) -> anyhow::Result<()> {
        let manifest = self.manifest.encoded()?;
        let binary = self.manifest.binary_path(directory);
        let parent = binary.parent().context("Plugin executable has no parent")?;
        let root = directory.canonicalize()?;
        ensure_directory(&directory.join("bin"), &root)?;
        ensure_directory(parent, &root)?;
        if self.manifest.verified_binary(directory).is_err() {
            staged_file(&binary, |file| {
                file.write_all(&self.binary)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
                }
                file.sync_all()?;
                Ok(())
            })?;
        }
        if let Some(changelog) = &self.changelog {
            let path = directory.join(changelog_name(changelog));
            staged_file(&path, |file| {
                file.write_all(changelog)?;
                file.sync_all()?;
                Ok(())
            })?;
        }
        staged_file(&directory.join("package.json"), |file| {
            file.write_all(&manifest)?;
            file.sync_all()?;
            Ok(())
        })
    }
}

fn changelog_name(bytes: &[u8]) -> String {
    format!("changelog-{}.md", sha256_hex(bytes))
}

fn ensure_directory(path: &Path, root: &Path) -> anyhow::Result<()> {
    if let Err(error) = std::fs::create_dir(path)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(error).with_context(|| format!("Could not create {}", path.display()));
    }
    let metadata = std::fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        ensure!(
            metadata.file_attributes() & REPARSE_POINT == 0,
            "Plugin directory is a reparse point: {}",
            path.display()
        );
    }
    ensure!(
        metadata.is_dir() && path.canonicalize()?.starts_with(root),
        "Plugin directory escapes its package: {}",
        path.display()
    );
    Ok(())
}

fn append(
    archive: &mut tar::Builder<impl std::io::Write>,
    path: &Path,
    bytes: &[u8],
    mode: u32,
) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(mode);
    header.set_entry_type(tar::EntryType::Regular);
    archive.append_data(&mut header, path, bytes)
}

fn staged_file(path: &Path, write: impl FnOnce(&mut std::fs::File) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let temp = path.with_file_name(format!(".plugin-{}.tmp", crate::session::ids::uuid_v4()));
    let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&temp)?;
    let result = write(&mut file);
    drop(file);
    let result = result
        .and_then(|()| std::fs::rename(&temp, path).with_context(|| format!("Could not replace {}", path.display())));
    if let Err(error) = result {
        if let Err(cleanup) = std::fs::remove_file(&temp) {
            bail!("{error:#}. Could not remove {}: {cleanup}", temp.display());
        }
        return Err(error);
    }
    Ok(())
}
