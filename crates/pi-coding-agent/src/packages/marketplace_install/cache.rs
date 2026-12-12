use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::packages::marketplace::remove_path;
use crate::packages::marketplace_index::{digest_hex, is_sha256};

const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;
const MARKER_BYTES: u64 = 130;

fn marker_path(binary: &Path) -> PathBuf {
    let mut name = binary.file_name().unwrap_or_default().to_os_string();
    name.push(".sha256");
    binary.with_file_name(name)
}

pub(super) fn is_cached(binary: &Path, sha256: &str, expected_executable_sha: Option<&str>) -> bool {
    let marker = marker_path(binary);
    if !std::fs::symlink_metadata(&marker).is_ok_and(|meta| meta.is_file() && meta.len() <= MARKER_BYTES) {
        return false;
    }
    let Ok(marker) = std::fs::read_to_string(marker) else { return false };
    let Some((archive_sha, executable_sha)) = marker.trim_end().split_once('\n') else { return false };
    archive_sha == sha256
        && is_sha256(executable_sha)
        && expected_executable_sha.is_none_or(|expected| executable_sha.eq_ignore_ascii_case(expected))
        && executable_digest(binary).is_ok_and(|digest| digest == executable_sha)
}

pub(super) fn executable_digest(binary: &Path) -> anyhow::Result<String> {
    let meta = std::fs::symlink_metadata(binary)?;
    if !meta.is_file() || meta.len() > MAX_EXECUTABLE_BYTES {
        bail!(
            "Marketplace executable {} must be a regular file of at most {MAX_EXECUTABLE_BYTES} bytes",
            binary.display()
        );
    }
    let mut reader = std::fs::File::open(binary)?.take(MAX_EXECUTABLE_BYTES + 1);
    let mut buffer = [0; 8192];
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    if reader.limit() == 0 {
        bail!("Marketplace executable {} exceeds {MAX_EXECUTABLE_BYTES} bytes", binary.display());
    }
    Ok(digest_hex(digest.finish()))
}

pub(super) fn place_binary(
    staged: &Path,
    binary: &Path,
    sha256: &str,
    expected_executable_sha: Option<&str>,
) -> anyhow::Result<()> {
    let parent = binary.parent().context("Marketplace binary path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let executable_sha = executable_digest(staged)?;
    if expected_executable_sha.is_some_and(|expected| !executable_sha.eq_ignore_ascii_case(expected)) {
        bail!("Marketplace executable SHA-256 does not match the signed index");
    }
    let marker = marker_path(binary);
    remove_path(&marker)?;
    if std::fs::symlink_metadata(binary).is_ok_and(|meta| !meta.is_file()) {
        remove_path(binary)?;
    }
    std::fs::rename(staged, binary).with_context(|| format!("Could not write {}", binary.display()))?;
    std::fs::write(&marker, format!("{sha256}\n{executable_sha}\n"))?;
    Ok(())
}
