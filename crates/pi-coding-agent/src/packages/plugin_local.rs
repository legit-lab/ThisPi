//! Cargo development and local package installation through the existing package manager.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};

use super::cli::PackageCommandOptions;
use super::plugin_bundle::PluginBundle;
use super::plugin_manifest::{PluginManifest, SDK_VERSION, validate_id};
use super::{PackageManager, PackageManagerOptions};
use crate::resources::brand::APP_NAME;
use crate::settings::{SettingsManager, SettingsOptions};

const CARGO: &str = include_str!("plugin_templates/Cargo.toml.txt");
const HELLO: &str = include_str!("plugin_templates/main.rs.txt");

#[derive(Default)]
pub(super) struct ActionArgs<'a> {
    pub path: Option<&'a str>,
    pub binary: Option<&'a str>,
    trust: bool,
}

impl<'a> ActionArgs<'a> {
    pub fn parse(args: &'a [String]) -> anyhow::Result<Self> {
        let mut parsed = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--trust" if !parsed.trust => parsed.trust = true,
                "--binary" if parsed.binary.is_none() => {
                    parsed.binary =
                        Some(args.next().filter(|value| !value.starts_with('-')).context("--binary requires a path")?);
                }
                other if !other.starts_with('-') && parsed.path.is_none() => parsed.path = Some(other),
                _ => bail!("Unexpected plugin argument {arg:?}. See {APP_NAME} plugin --help."),
            }
        }
        Ok(parsed)
    }
}

pub(super) fn one(args: &[String]) -> Option<&str> {
    match args {
        [arg] if !arg.starts_with('-') => Some(arg),
        _ => None,
    }
}

pub(super) fn require_trust(args: &ActionArgs<'_>) -> anyhow::Result<()> {
    ensure!(
        args.trust,
        "Review the source with '{APP_NAME} plugin inspect' and repeat with --trust to approve native code."
    );
    Ok(())
}

pub(super) fn local_action(
    action: &str,
    args: &[String],
    cwd: &Path,
    options: &PackageCommandOptions,
) -> anyhow::Result<Option<String>> {
    match action {
        "--version" | "version" if args.is_empty() => {
            return Ok(Some(format!("ThisPi {} | plugin protocol 1 | SDK {SDK_VERSION}", crate::platform::VERSION)));
        }
        "create" => {
            let id = one(args).context("Expected one plugin ID")?;
            return scaffold(cwd, id).map(Some);
        }
        "remove" => {
            let id = one(args).context("Expected one installed plugin ID")?;
            return remove(options, id).map(Some);
        }
        "build" | "test" | "validate" | "inspect" | "package" | "install" | "update" => (),
        _ => bail!("Unknown plugin command {action:?}. See {APP_NAME} plugin --help."),
    }
    let parsed = ActionArgs::parse(args)?;
    let changes_install = matches!(action, "install" | "update");
    if changes_install {
        require_trust(&parsed)?;
        ensure!(parsed.path.is_some(), "Expected a plugin directory or .tar.gz package");
    } else {
        ensure!(!parsed.trust, "--trust is for install and update");
    }
    ensure!(
        parsed.binary.is_none() || changes_install || action == "package",
        "--binary is for package, install and update"
    );
    let input = parsed.path.unwrap_or(".");
    let mut path = cwd.join(input);
    if action == "inspect" && !path.exists() && validate_id(input).is_ok() {
        path = options.agent_dir.join("plugins").join(input);
    }
    let message = match action {
        "validate" | "inspect" => {
            let manifest = if path.is_dir() {
                let manifest = PluginManifest::read(&path)?;
                if manifest.pi.plugin.sha256.is_some() {
                    manifest.verified_binary(&path)?;
                }
                manifest
            } else {
                PluginBundle::read(&path)?.manifest
            };
            if action == "inspect" {
                serde_json::to_string_pretty(&manifest)?
            } else {
                format!("Valid plugin {} {}", manifest.name, manifest.version)
            }
        }
        "build" | "test" => {
            PluginManifest::read(&path)?;
            run_cargo(&path, action)?;
            return Ok(None);
        }
        "package" => {
            ensure!(path.is_dir(), "Package expects a plugin directory");
            let source = prepare_bundle(&path, parsed.binary.map(|binary| cwd.join(binary)))?;
            let archive = source.package(&path)?;
            format!("Packaged {}", archive.display())
        }
        "install" | "update" => {
            let bundle = prepare_bundle(&path, parsed.binary.map(|binary| cwd.join(binary)))?;
            install(options, &bundle, action)?
        }
        _ => bail!("Unknown plugin command {action}"),
    };
    Ok(Some(message))
}

fn scaffold(cwd: &Path, id: &str) -> anyhow::Result<String> {
    validate_id(id)?;
    let root = cwd.join(id);
    std::fs::create_dir(&root).with_context(|| format!("Could not create {}", root.display()))?;
    std::fs::create_dir(root.join("src"))?;
    std::fs::write(root.join("Cargo.toml"), CARGO.replace("__ID__", id))?;
    std::fs::write(root.join("src/main.rs"), HELLO.replace("__ID__", id))?;
    std::fs::write(root.join(".gitignore"), "/target/\n/*.tar.gz\n")?;
    let manifest = json!({
        "name": id, "version": "0.1.0", "description": "A native greeting plugin",
        "author": "Unspecified", "license": "UNLICENSED",
        "pi": {
            "native": [{"command": format!("bin/{id}")}],
            "plugin": {"schemaVersion": 1, "protocolVersion": 1, "sdkVersion": SDK_VERSION,
                "minPiVersion": crate::platform::VERSION, "capabilities": ["tools"], "permissions": []}
        }
    });
    std::fs::write(root.join("package.json"), serde_json::to_vec_pretty(&manifest)?)?;
    let readme = format!(
        "# {id}\n\nA Rust plugin for ThisPi. Set the author and license in `package.json` before distribution.\n\n```powershell\ncargo build --release\n{APP_NAME} plugin test\n{APP_NAME} plugin package\n{APP_NAME} plugin install . --trust\n```\n"
    );
    std::fs::write(root.join("README.md"), readme)?;
    Ok(format!("Created {}", root.display()))
}

fn cargo(root: &Path) -> std::process::Command {
    let mut cargo = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.current_dir(root);
    cargo
}

fn run_cargo(root: &Path, action: &str) -> anyhow::Result<()> {
    let mut cmd = cargo(root);
    cmd.arg(action);
    if action == "build" {
        cmd.arg("--release");
    }
    if root.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    let status = cmd.status().context("Could not start Cargo. Install the Rust toolchain and check PATH.")?;
    ensure!(status.success(), "cargo {action} failed ({status})");
    Ok(())
}

fn cargo_binary(root: &Path, id: &str) -> anyhow::Result<PathBuf> {
    let output = cargo(root)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .context("Could not start Cargo")?;
    ensure!(output.status.success(), "cargo metadata failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let target = metadata["target_directory"].as_str().context("Cargo metadata has no target directory")?;
    let release = Path::new(target).join("release");
    Ok(super::manifest::native_program(&release, id))
}

fn prepare_bundle(path: &Path, explicit_binary: Option<PathBuf>) -> anyhow::Result<PluginBundle> {
    if !path.is_dir() {
        ensure!(explicit_binary.is_none(), "A plugin archive already contains its executable");
        return PluginBundle::read(path);
    }
    let manifest = PluginManifest::read(path)?;
    if manifest.pi.plugin.sha256.is_some() && explicit_binary.is_none() {
        return PluginBundle::from_directory(manifest, path);
    }
    let binary = match explicit_binary {
        Some(path) => path,
        None => cargo_binary(path, &manifest.name)?,
    };
    PluginBundle::from_binary(manifest, path, &binary).with_context(|| {
        format!("Could not package {}. Run {APP_NAME} plugin build or provide --binary <path>", binary.display())
    })
}

fn manager(options: &PackageCommandOptions) -> PackageManager {
    let settings =
        Arc::new(SettingsManager::create(&options.cwd, &options.agent_dir, SettingsOptions { project_trusted: false }));
    PackageManager::new(PackageManagerOptions::new(&options.cwd, &options.agent_dir, settings))
}

fn install(options: &PackageCommandOptions, bundle: &PluginBundle, action: &str) -> anyhow::Result<String> {
    let root = options.agent_dir.join("plugins");
    let _lock = super::marketplace_lock::acquire(&root, super::marketplace_lock::LOCK_TIMEOUT)?;
    let manifest = &bundle.manifest;
    let path = root.join(&manifest.name);
    let source = path.to_str().context("Installed plugin path is not valid UTF-8")?;
    let manager = manager(options);
    let updating = action == "update";
    if updating {
        let previous = installed_manifest(&path, &manifest.name)?;
        let version = semver::Version::parse(&manifest.version)?;
        let previous_version = semver::Version::parse(&previous.version)?;
        ensure!(
            version.cmp_precedence(&previous_version).is_gt(),
            "Plugin update must be newer than {}",
            previous.version
        );
    } else {
        std::fs::create_dir(&path).with_context(|| {
            format!("Could not create {}. Use plugin update if it is already installed.", path.display())
        })?;
    }
    let result = bundle.install(&path);
    if updating {
        result?;
    } else if let Err(error) = result.and_then(|()| manager.add_source_to_settings(source, false).map(|_| ())) {
        super::marketplace::remove_path(&path)
            .with_context(|| format!("{error:#}. Could not roll back {}", path.display()))?;
        return Err(error);
    }
    let verb = if updating { "Updated" } else { "Installed" };
    Ok(format!("{verb} {} {}.{}", manifest.name, manifest.version, super::APPLY_HINT))
}

fn installed_manifest(path: &Path, id: &str) -> anyhow::Result<PluginManifest> {
    ensure!(std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()), "Plugin {id} is not installed");
    let manifest = PluginManifest::read(path)?;
    ensure!(
        manifest.name == id && manifest.pi.plugin.sha256.is_some(),
        "Unexpected installed plugin manifest for {id}"
    );
    Ok(manifest)
}

fn remove(options: &PackageCommandOptions, id: &str) -> anyhow::Result<String> {
    validate_id(id)?;
    let root = options.agent_dir.join("plugins");
    let _lock = super::marketplace_lock::acquire(&root, super::marketplace_lock::LOCK_TIMEOUT)?;
    let path = root.join(id);
    ensure!(std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()), "Plugin {id} is not installed");
    let source = path.to_str().context("Installed plugin path is not valid UTF-8")?;
    manager(options).remove_source_from_settings(source, false)?;
    super::marketplace::remove_path(&path)
        .with_context(|| format!("Could not remove {id}. Close active ThisPi sessions and retry."))?;
    Ok(format!("Removed {id}.{}", super::APPLY_HINT))
}
