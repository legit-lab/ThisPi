//! The `pi` key of a package's `package.json` (upstream `core/pi-manifest.ts`), gallery
//! metadata, and the host-provided dependency rules of `docs/packages.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::marketplace_install::{MANAGED_KEY, ManagedMetadata};

mod native_format;
pub(crate) use native_format::validate_native_program;

use crate::resources::{ResolvedResource, ResourceType};

/// Resource entries a package declares under `pi` in `package.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiManifest {
    /// `pi.extensions`, plus [`NATIVE_MANIFEST_ENTRY`] when the package has `pi.native` entries.
    pub extensions: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub prompts: Option<Vec<String>>,
    pub themes: Option<Vec<String>>,
    pub changelog_path: Option<String>,
    /// Gallery preview image and video.
    pub image: Option<String>,
    pub video: Option<String>,
}

impl PiManifest {
    pub fn entries(&self, kind: ResourceType) -> Option<&Vec<String>> {
        match kind {
            ResourceType::Extensions => self.extensions.as_ref(),
            ResourceType::Skills => self.skills.as_ref(),
            ResourceType::Prompts => self.prompts.as_ref(),
            ResourceType::Themes => self.themes.as_ref(),
        }
    }
}

/// The keyword that lists an npm package in the pi package gallery.
pub const GALLERY_KEYWORD: &str = "pi-package";

/// Packages pi supplies to extensions; they belong in `peerDependencies` with `"*"`.
pub const HOST_PROVIDED_EXTENSION_PACKAGES: [&str; 10] = [
    "@earendil-works/pi-agent-core",
    "@earendil-works/pi-ai",
    "@earendil-works/pi-coding-agent",
    "@earendil-works/pi-tui",
    "@mariozechner/pi-agent-core",
    "@mariozechner/pi-ai",
    "@mariozechner/pi-coding-agent",
    "@mariozechner/pi-tui",
    "@sinclair/typebox",
    "typebox",
];

/// Parse a `package.json`, ignoring a byte order mark. `None` when missing or invalid.
pub fn read_package_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    items.iter().map(|item| item.as_str().map(String::from)).collect()
}

/// The `pi` manifest of a `package.json`; `None` when the file or the `pi` object is missing.
/// A resource list counts only when it is an array of strings.
pub fn read_pi_manifest(package_json: &Path) -> Option<PiManifest> {
    let package = read_package_json(package_json)?;
    let pi = package.as_object()?.get("pi")?.as_object()?;
    let text = |key: &str| pi.get(key).and_then(Value::as_str).map(String::from);
    if pi.contains_key("plugin") {
        return Some(PiManifest {
            extensions: Some(vec![NATIVE_MANIFEST_ENTRY.into()]),
            changelog_path: text("changelogPath"),
            ..PiManifest::default()
        });
    }
    let mut extensions = string_list(pi.get("extensions"));
    if !native_entries(&package).is_empty() {
        extensions.get_or_insert_with(Vec::new).push(NATIVE_MANIFEST_ENTRY.into());
    }
    Some(PiManifest {
        extensions,
        skills: string_list(pi.get("skills")),
        prompts: string_list(pi.get("prompts")),
        themes: string_list(pi.get("themes")),
        changelog_path: text("changelogPath"),
        image: text("image"),
        video: text("video"),
    })
}

pub(super) const DEFAULT_CHANGELOG_PATH: &str = "CHANGELOG.md";

pub(crate) fn contained_package_file(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let file = path.canonicalize().ok()?;
    (file != root && file.starts_with(&root) && file.is_file()).then_some(file)
}

pub(super) fn resolve_package_changelog_path(root: &Path, configured: Option<&str>) -> Option<PathBuf> {
    let configured = configured.unwrap_or(DEFAULT_CHANGELOG_PATH);
    if configured.is_empty() {
        return None;
    }
    let candidate = crate::resources::paths::normalize(&root.join(configured));
    contained_package_file(root, &candidate).map(|_| candidate)
}

pub(super) fn native_extension_paths(package_json: &Path) -> Vec<PathBuf> {
    let Some(package) = read_package_json(package_json) else { return Vec::new() };
    let root = package_json.parent().unwrap_or(Path::new("."));
    if package.pointer("/pi/plugin").is_some() {
        return match super::plugin_manifest::PluginManifest::read(root) {
            Ok(manifest) if manifest.pi.plugin.sha256.is_some() => {
                vec![PathBuf::from(format!("native:{0}/{0}", manifest.name))]
            }
            _ => Vec::new(),
        };
    }
    declared_native_commands(&package, root).map(|command| PathBuf::from(command.extension_path)).collect()
}

/// The extension entry that stands for a package's `pi.native` programs.
pub const NATIVE_MANIFEST_ENTRY: &str = "package.json";

/// One `pi.native` entry of a `package.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeEntry {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// The `pi.native` entries of a parsed `package.json`; entries without `command` are skipped.
pub fn native_entries(package: &Value) -> Vec<NativeEntry> {
    let Some(entries) = package.pointer("/pi/native").and_then(Value::as_array) else { return Vec::new() };
    entries
        .iter()
        .filter_map(|entry| {
            let command = entry.get("command")?.as_str()?.to_string();
            let args = string_list(entry.get("args")).unwrap_or_default();
            let env = entry.get("env").and_then(Value::as_object).map(|env| {
                env.iter().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string()))).collect()
            });
            Some(NativeEntry { command, args, env: env.unwrap_or_default() })
        })
        .collect()
}

/// A native entry resolved against its package: the program to start and the extension path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeCommand {
    /// `native:<package name>/<args[0] or file name>`.
    pub extension_path: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub permissions: Option<BTreeSet<String>>,
    pub plugin_id: Option<String>,
}

/// The program of `command`: relative paths start at `dir`; Windows programs get `.exe`.
pub fn native_program(dir: &Path, command: &str) -> PathBuf {
    let path = dir.join(command);
    if cfg!(windows) && path.extension().is_none() { path.with_extension("exe") } else { path }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn checked_program(command: NativeCommand) -> anyhow::Result<NativeCommand> {
    #[cfg(not(feature = "compatibility"))]
    validate_native_program(&command.program)?;
    Ok(command)
}

fn declared_native_commands(package: &Value, dir: &Path) -> impl Iterator<Item = NativeCommand> {
    let name = package.get("name").and_then(Value::as_str).map(String::from).unwrap_or_else(|| file_name(dir));
    native_entries(package).into_iter().map(move |entry| {
        let program = native_program(dir, &entry.command);
        let stem = program.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let label = entry.args.first().map(|arg| file_name(Path::new(arg))).filter(|arg| !arg.is_empty());
        NativeCommand {
            extension_path: format!("native:{name}/{}", label.unwrap_or(stem)),
            program,
            args: entry.args,
            env: entry.env,
            permissions: None,
            plugin_id: None,
        }
    })
}

fn marketplace_command(package: &Value, dir: &Path, metadata: &Value) -> anyhow::Result<NativeCommand> {
    use anyhow::{Context, bail};

    let metadata: ManagedMetadata = serde_json::from_value(metadata.clone())?;
    let plugin_id = package.pointer("/piMarketplace/name").and_then(Value::as_str).context("Missing plugin ID")?;
    super::plugin_manifest::validate_id(plugin_id)?;
    let mut declared = declared_native_commands(package, dir);
    let mut command = declared.next().context("Missing managed marketplace entry point")?;
    if declared.next().is_some() || !command.env.is_empty() {
        bail!("Managed marketplace plugins need one command with no environment overrides");
    }
    metadata.verify(&command.program)?;
    command.permissions = Some(metadata.permissions);
    command.plugin_id = Some(plugin_id.into());
    checked_program(command)
}

/// The native programs of the `package.json` at `package_json`.
pub fn native_commands(package_json: &Path) -> Vec<NativeCommand> {
    let Some(package) = read_package_json(package_json) else { return Vec::new() };
    let dir = package_json.parent().unwrap_or(Path::new("."));
    if package.pointer("/pi/plugin").is_some() {
        let result = super::plugin_manifest::PluginManifest::read(dir).and_then(|manifest| {
            manifest.verified_binary(dir)?;
            checked_program(NativeCommand {
                extension_path: format!("native:{0}/{0}", manifest.name),
                program: manifest.binary_path(dir),
                args: Vec::new(),
                env: BTreeMap::new(),
                permissions: Some(manifest.pi.plugin.permissions),
                plugin_id: Some(manifest.name),
            })
        });
        return match result {
            Ok(command) => vec![command],
            Err(error) => {
                eprintln!("Plugin {} skipped: {error:#}", package_json.display());
                Vec::new()
            }
        };
    }
    if let Some(metadata) = package.get(MANAGED_KEY) {
        return match marketplace_command(&package, dir, metadata) {
            Ok(command) => vec![command],
            Err(error) => {
                eprintln!("Marketplace plugin {} skipped: {error:#}", package_json.display());
                Vec::new()
            }
        };
    }
    declared_native_commands(&package, dir)
        .filter_map(|command| match checked_program(command) {
            Ok(command) => Some(command),
            Err(error) => {
                eprintln!("Native extension in {} skipped: {error:#}", package_json.display());
                None
            }
        })
        .collect()
}

/// The `version` of the `package.json` in `dir`.
pub fn installed_version(dir: &Path) -> Option<String> {
    let package = read_package_json(&dir.join("package.json"))?;
    package.get("version")?.as_str().map(String::from)
}

/// Gallery listing data of a package: it is listed when its keywords include `pi-package`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GalleryInfo {
    pub name: Option<String>,
    pub description: Option<String>,
    pub listed: bool,
    pub image: Option<String>,
    pub video: Option<String>,
}

pub fn gallery_info(package: &Value) -> GalleryInfo {
    let text = |key: &str| package.get(key).and_then(Value::as_str).map(String::from);
    let keywords = string_list(package.get("keywords")).unwrap_or_default();
    let pi = package.get("pi");
    let media = |key: &str| pi.and_then(|pi| pi.get(key)).and_then(Value::as_str).map(String::from);
    GalleryInfo {
        name: text("name"),
        description: text("description"),
        listed: keywords.iter().any(|keyword| keyword == GALLERY_KEYWORD),
        image: media("image"),
        video: media("video"),
    }
}

fn dependency_names(package: &Value, key: &str) -> Vec<String> {
    package.get(key).and_then(Value::as_object).map(|deps| deps.keys().cloned().collect()).unwrap_or_default()
}

/// The warning for host-provided packages listed in `dependencies` of `package_json`.
pub fn host_dependency_warning(package_json: &Path) -> Option<String> {
    let package = read_package_json(package_json)?;
    let mut host: Vec<String> = dependency_names(&package, "dependencies")
        .into_iter()
        .filter(|name| HOST_PROVIDED_EXTENSION_PACKAGES.contains(&name.as_str()))
        .collect();
    if host.is_empty() {
        return None;
    }
    host.sort();
    Some(format!(
        "Host-provided extension packages must be declared in peerDependencies with a \"*\" range, not dependencies: {}. Installed copies can bypass the extension loader and create duplicate runtime modules.",
        host.join(", ")
    ))
}

/// Extension warnings for every package root among `extensions` (upstream
/// `collectExtensionPackageWarnings`): `(package.json path, warning)`.
pub fn collect_extension_package_warnings(extensions: &[ResolvedResource]) -> Vec<(PathBuf, String)> {
    let mut roots: Vec<&PathBuf> =
        extensions.iter().filter_map(|resource| resource.metadata.package_root.as_ref()).collect();
    roots.dedup();
    let mut seen = std::collections::HashSet::new();
    roots
        .into_iter()
        .filter(|root| seen.insert(root.to_path_buf()))
        .filter_map(|root| {
            let path = root.join("package.json");
            host_dependency_warning(&path).map(|warning| (path, warning))
        })
        .collect()
}

/// Whether `dir/package.json` declares runtime `dependencies` that are absent from
/// `dir/node_modules` (upstream `hasMissingGitDependencies`).
pub fn has_missing_dependencies(dir: &Path) -> bool {
    let Some(package) = read_package_json(&dir.join("package.json")) else { return false };
    let modules = crate::resources::paths::normalize(&dir.join("node_modules"));
    dependency_names(&package, "dependencies").iter().any(|name| {
        let path = crate::resources::paths::normalize(&modules.join(name));
        path != modules && path.starts_with(&modules) && !path.exists()
    })
}

/// Whether `dir/package.json` declares any runtime `dependencies`.
pub fn has_dependencies(dir: &Path) -> bool {
    read_package_json(&dir.join("package.json"))
        .is_some_and(|package| !dependency_names(&package, "dependencies").is_empty())
}
