use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::packages::{CommandOutput, PackageCommandOptions, manifest::native_program, run_config_command};

const ID: &str = "fixture-plugin";
const SDK_REV: &str = "a56a57a1d2602a1af08861c754c00d8255d2041b";
const FIRST_BINARY: &[u8] = b"fixture binary v1";
const SECOND_BINARY: &[u8] = b"fixture binary v2";

struct Fixture {
    _root: tempfile::TempDir,
    options: PackageCommandOptions,
}

#[derive(Debug, PartialEq, Eq)]
struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn success(self) -> String {
        assert_eq!(self.code, Some(0), "{self:?}");
        self.stdout
    }

    fn failure(self) -> String {
        assert_eq!(self.code, Some(1), "{self:?}");
        assert!(!self.stderr.is_empty(), "{self:?}");
        self.stderr
    }
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project with spaces");
        fs::create_dir(&cwd).unwrap();
        let mut options = PackageCommandOptions::new(cwd, root.path().join("agent"));
        options.home = root.path().join("home");
        options.offline = Some(true);
        Self { _root: root, options }
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut options = self.options.clone();
        let (stdout, out) = CommandOutput::capture();
        let (stderr, err) = CommandOutput::capture();
        options.stdout = stdout;
        options.stderr = stderr;
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let code = run_config_command(&args, &options, None).await;
        let stdout = String::from_utf8(out.lock().unwrap().to_vec()).unwrap();
        let stderr = String::from_utf8(err.lock().unwrap().to_vec()).unwrap();
        Output { code, stdout, stderr }
    }

    async fn create(&self) -> PathBuf {
        self.run(&["plugin", "create", ID]).await.success();
        self.options.cwd.join(ID)
    }

    async fn package(&self, project: &Path, version: &str, bytes: &[u8]) -> PathBuf {
        let binary = self.write_binary(bytes);
        self.run(&["plugin", "package", path_arg(project), "--binary", path_arg(&binary)]).await.success();
        let bundle = project.join(format!("{ID}-{version}-{}.tar.gz", host_platform()));
        assert!(bundle.is_file(), "{}", bundle.display());
        bundle
    }

    fn write_binary(&self, bytes: &[u8]) -> PathBuf {
        let binary = self.options.cwd.join("externally built binary");
        fs::write(&binary, bytes).unwrap();
        binary
    }

    fn installed(&self) -> PathBuf {
        self.options.agent_dir.join("plugins").join(ID)
    }

    fn settings_path(&self) -> PathBuf {
        self.options.agent_dir.join("settings.json")
    }

    fn assert_uninstalled(&self) {
        assert!(!self.installed().exists());
        assert!(!self.settings_path().exists());
    }

    fn assert_installed(&self, version: &str, bytes: &[u8]) {
        let dir = self.installed();
        let manifest = read_json(&dir.join("package.json"));
        assert_eq!(manifest["name"], ID);
        assert_eq!(manifest["version"], version);
        assert_eq!(manifest["pi"]["plugin"]["platform"], host_platform());
        let command = manifest["pi"]["native"][0]["command"].as_str().unwrap();
        assert_eq!(fs::read(native_program(&dir, command)).unwrap(), bytes);
        let settings = read_json(&self.settings_path());
        let packages = settings["packages"].as_array().unwrap();
        assert_eq!(packages.len(), 1, "{settings}");
        let source = packages[0].as_str().or_else(|| packages[0]["source"].as_str()).unwrap();
        assert_eq!(self.options.agent_dir.join(source).canonicalize().unwrap(), dir.canonicalize().unwrap());
    }
}

fn host_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn path_arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write_json(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn set_version(project: &Path, version: &str) {
    let manifest_path = project.join("package.json");
    let mut manifest = read_json(&manifest_path);
    let old = manifest["version"].as_str().unwrap();
    let cargo = project.join("Cargo.toml");
    let cargo_text = fs::read_to_string(&cargo).unwrap();
    fs::write(&cargo, cargo_text.replacen(&format!("version = \"{old}\""), &format!("version = \"{version}\""), 1))
        .unwrap();
    manifest["version"] = json!(version);
    write_json(&manifest_path, &manifest);
}

fn corrupt_bundle(bundle: &Path, bytes: &[u8]) -> PathBuf {
    let mut decoder = flate2::read::GzDecoder::new(fs::File::open(bundle).unwrap());
    let mut tar = Vec::new();
    decoder.read_to_end(&mut tar).unwrap();
    // Preserve the archive headers and manifest so admission reaches checksum verification.
    let offset = tar.windows(bytes.len()).position(|window| window == bytes).unwrap();
    tar[offset] ^= 1;
    let output = bundle.with_file_name("modified.tar.gz");
    let mut encoder = flate2::write::GzEncoder::new(fs::File::create(&output).unwrap(), flate2::Compression::default());
    encoder.write_all(&tar).unwrap();
    encoder.finish().unwrap();
    output
}

#[tokio::test]
async fn scaffold_validates_inspects_and_rejects_invalid_ids() {
    let fixture = Fixture::new();
    for id in ["../outside", "bad/name", "two.words", "Uppercase", "con"] {
        fixture.run(&["plugin", "create", id]).await.failure();
    }
    assert_eq!(fs::read_dir(&fixture.options.cwd).unwrap().count(), 0);
    assert!(!fixture.options.cwd.with_file_name("outside").exists());

    let project = fixture.create().await;
    let cargo = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    let sdk = cargo.lines().find(|line| line.trim_start().starts_with("pi-ext-sdk")).unwrap();
    assert!(sdk.contains("https://github.com/yannelli/pi-rust-extensions"), "{sdk}");
    assert!(!sdk.contains("branch"), "{sdk}");
    assert!(sdk.contains(&format!("rev = \"{SDK_REV}\"")), "{sdk}");
    let manifest = read_json(&project.join("package.json"));
    assert_eq!(manifest["name"], ID);
    assert_eq!(manifest["pi"]["plugin"]["sdkVersion"], "0.5.28");
    assert_eq!(manifest["pi"]["plugin"]["protocolVersion"], 1);
    assert!(project.join("src/main.rs").is_file());

    let mut fixture = fixture;
    fixture.options.cwd = project.clone();
    fixture.run(&["plugin", "validate"]).await.success();
    let inspected = fixture.run(&["plugin", "inspect", path_arg(&project)]).await.success();
    assert!(inspected.contains(ID), "{inspected}");
    assert!(inspected.contains("0.5.28"), "{inspected}");
    fixture.assert_uninstalled();
}

#[tokio::test]
async fn bundle_install_requires_trust_and_supports_listing_toggles_and_removal() {
    let mut fixture = Fixture::new();
    let project = fixture.create().await;
    set_version(&project, "1.0.0");
    let bundle = fixture.package(&project, "1.0.0", FIRST_BINARY).await;
    fixture.run(&["plugin", "validate", path_arg(&bundle)]).await.success();
    fixture.options.cwd = fixture.options.cwd.join("consumer");
    fs::create_dir(&fixture.options.cwd).unwrap();
    let denied = fixture.run(&["plugin", "install", path_arg(&bundle)]).await.failure();
    assert!(denied.contains("--trust"), "{denied}");
    fixture.assert_uninstalled();
    assert!(!fixture.options.agent_dir.exists());

    fixture.run(&["plugin", "install", path_arg(&bundle), "--trust"]).await.success();
    fixture.assert_installed("1.0.0", FIRST_BINARY);
    let inspected = fixture.run(&["plugin", "inspect", ID]).await.success();
    assert_eq!(
        serde_json::from_str::<Value>(&inspected).unwrap(),
        read_json(&fixture.installed().join("package.json"))
    );
    let enabled = fixture.run(&["plugin", "list"]).await.success();
    assert!(enabled.lines().any(|line| line.starts_with("[x] ") && line.contains(ID)), "{enabled}");
    fixture.run(&["plugin", "disable", ID]).await.success();
    let disabled = fixture.run(&["plugin", "list"]).await.success();
    assert!(disabled.lines().any(|line| line.starts_with("[ ] ") && line.contains(ID)), "{disabled}");
    fixture.run(&["plugin", "enable", ID]).await.success();
    assert_eq!(fixture.run(&["plugin", "list"]).await.success(), enabled);

    fixture.run(&["plugin", "remove", ID]).await.success();
    assert!(!fixture.installed().exists());
    assert_eq!(read_json(&fixture.settings_path())["packages"], json!([]));
    assert!(!fixture.run(&["plugin", "list"]).await.success().contains(ID));
    assert!(bundle.is_file());
}

#[tokio::test]
async fn package_changelog_survives_bundle_install_and_directory_update() {
    let fixture = Fixture::new();
    let project = fixture.create().await;
    set_version(&project, "1.0.0");
    let first = "## [1.0.0]\n\n- First release";
    fs::write(project.join("CHANGELOG.md"), first).unwrap();
    let bundle = fixture.package(&project, "1.0.0", FIRST_BINARY).await;
    fixture.run(&["plugin", "install", path_arg(&bundle), "--trust"]).await.success();
    let installed = fixture.installed();
    let installed_manifest = installed.join("package.json");
    let installed_notes = || {
        let manifest = read_json(&installed_manifest);
        installed.join(manifest["pi"]["changelogPath"].as_str().unwrap())
    };
    let first_path = installed_notes();
    assert_eq!(fs::read_to_string(&first_path).unwrap(), first);

    set_version(&project, "1.1.0");
    let source_manifest = project.join("package.json");
    let mut manifest = read_json(&source_manifest);
    manifest["pi"]["changelogPath"] = json!("notes/release.md");
    write_json(&source_manifest, &manifest);
    let second = "## [1.1.0]\n\n- Updated release";
    fs::create_dir(project.join("notes")).unwrap();
    fs::write(project.join("notes/release.md"), second).unwrap();
    let binary = fixture.write_binary(SECOND_BINARY);
    fixture.run(&["plugin", "update", path_arg(&project), "--trust", "--binary", path_arg(&binary)]).await.success();
    assert_eq!(fs::read_to_string(installed_notes()).unwrap(), second);
    assert_eq!(fs::read_to_string(first_path).unwrap(), first);

    set_version(&project, "1.2.0");
    let mut manifest = read_json(&source_manifest);
    manifest["pi"]["changelogPath"] = json!("");
    write_json(&source_manifest, &manifest);
    let bundle = fixture.package(&project, "1.2.0", SECOND_BINARY).await;
    fixture.run(&["plugin", "update", path_arg(&bundle), "--trust"]).await.success();
    assert_eq!(read_json(&installed_manifest)["pi"]["changelogPath"], "");
}

#[tokio::test]
async fn directory_update_requires_trust_an_existing_install_and_a_newer_version() {
    let fixture = Fixture::new();
    let project = fixture.create().await;
    let binary = fixture.write_binary(FIRST_BINARY);
    let project_arg = path_arg(&project);
    let binary_arg = path_arg(&binary);
    set_version(&project, "1.0.0");
    let update = ["plugin", "update", project_arg, "--trust", "--binary", binary_arg];
    let missing = fixture.run(&update).await.failure();
    assert!(missing.contains("not installed"), "{missing}");
    fixture.assert_uninstalled();
    fixture.run(&["plugin", "install", project_arg, "--trust", "--binary", binary_arg]).await.success();
    fixture.assert_installed("1.0.0", FIRST_BINARY);

    fixture.write_binary(SECOND_BINARY);
    let settings = fs::read(fixture.settings_path()).unwrap();
    for version in ["1.0.0", "0.9.0"] {
        set_version(&project, version);
        let rejected = fixture.run(&update).await.failure();
        assert!(rejected.contains("newer"), "{rejected}");
        fixture.assert_installed("1.0.0", FIRST_BINARY);
        assert_eq!(fs::read(fixture.settings_path()).unwrap(), settings);
    }

    set_version(&project, "1.1.0");
    let denied = fixture.run(&["plugin", "update", project_arg, "--binary", binary_arg]).await.failure();
    assert!(denied.contains("--trust"), "{denied}");
    fixture.assert_installed("1.0.0", FIRST_BINARY);
    assert_eq!(fs::read(fixture.settings_path()).unwrap(), settings);
    fixture.run(&update).await.success();
    fixture.assert_installed("1.1.0", SECOND_BINARY);
}

#[tokio::test]
async fn corrupt_and_incompatible_artifacts_leave_installation_unchanged() {
    let fixture = Fixture::new();
    let project = fixture.create().await;
    set_version(&project, "1.0.0");
    let first = fixture.package(&project, "1.0.0", FIRST_BINARY).await;
    let corrupt = corrupt_bundle(&first, FIRST_BINARY);
    let error = fixture.run(&["plugin", "install", path_arg(&corrupt), "--trust"]).await.failure();
    assert!(error.contains("SHA-256"), "{error}");
    fixture.assert_uninstalled();
    fixture.run(&["plugin", "install", path_arg(&first), "--trust"]).await.success();
    let settings = fs::read(fixture.settings_path()).unwrap();

    set_version(&project, "1.1.0");
    let second = fixture.package(&project, "1.1.0", SECOND_BINARY).await;
    let corrupt = corrupt_bundle(&second, SECOND_BINARY);
    let error = fixture.run(&["plugin", "update", path_arg(&corrupt), "--trust"]).await.failure();
    assert!(error.contains("SHA-256"), "{error}");
    fixture.assert_installed("1.0.0", FIRST_BINARY);
    assert_eq!(fs::read(fixture.settings_path()).unwrap(), settings);

    let manifest_path = project.join("package.json");
    let mut manifest = read_json(&manifest_path);
    manifest["pi"]["plugin"]["protocolVersion"] = json!(999);
    write_json(&manifest_path, &manifest);
    let error = fixture.run(&["plugin", "validate", path_arg(&project)]).await.failure();
    assert!(error.contains("protocol"), "{error}");
    let binary = fixture.write_binary(SECOND_BINARY);
    let error = fixture
        .run(&["plugin", "update", path_arg(&project), "--trust", "--binary", path_arg(&binary)])
        .await
        .failure();
    assert!(error.contains("protocol"), "{error}");
    fixture.assert_installed("1.0.0", FIRST_BINARY);
    assert_eq!(fs::read(fixture.settings_path()).unwrap(), settings);

    fixture.run(&["plugin", "update", path_arg(&second), "--trust"]).await.success();
    fixture.assert_installed("1.1.0", SECOND_BINARY);
}

#[tokio::test]
async fn legacy_extensions_keep_their_commands_and_search_is_forwarded() {
    let fixture = Fixture::new();
    let legacy = fixture.options.cwd.join("legacy");
    fs::create_dir(&legacy).unwrap();
    write_json(&legacy.join("package.json"), &json!({"name": "legacy", "pi": {"extensions": ["index.ts"]}}));
    fs::write(legacy.join("index.ts"), "export default function () {}\n").unwrap();
    fixture.run(&["extensions", "install", "./legacy"]).await.success();
    let settings = fs::read(fixture.settings_path()).unwrap();
    let extensions = fixture.run(&["extensions", "list"]).await.success();
    assert!(extensions.contains("index.ts"), "{extensions}");
    fixture.run(&["plugin", "validate", path_arg(&legacy)]).await.failure();
    assert_eq!(fixture.run(&["extensions", "list"]).await.success(), extensions);
    assert_eq!(fs::read(fixture.settings_path()).unwrap(), settings);

    let plugin = fixture.run(&["plugin", "search", "example"]).await;
    let legacy = fixture.run(&["extensions", "search", "example"]).await;
    assert_eq!(plugin, legacy);
    let error = plugin.failure();
    assert!(error.to_lowercase().contains("offline"), "{error}");
    fixture.run(&["extensions", "remove", "./legacy"]).await.success();
    assert_eq!(read_json(&fixture.settings_path())["packages"], json!([]));
}

#[tokio::test]
async fn cached_marketplace_packages_and_local_hello_resolve_online_and_offline() {
    use std::sync::Arc;

    use crate::packages::{PackageManager, PackageManagerOptions, marketplace::host_target};
    use crate::resources::{ResourceLoader, ResourceLoaderOptions};
    use crate::settings::{SettingsManager, SettingsOptions};

    let fixture = Fixture::new();
    let cwd = &fixture.options.cwd;
    let agent = &fixture.options.agent_dir;
    let binary = b"\x7fELF fixture";
    fixture.run(&["plugin", "create", "hello"]).await.success();
    let hello = cwd.join("hello");
    let hello_binary = fixture.write_binary(binary);
    fixture
        .run(&["plugin", "install", path_arg(&hello), "--binary", path_arg(&hello_binary), "--trust"])
        .await
        .success();

    let tag = "v0.5.28";
    let target = host_target().unwrap();
    let bin_dir = agent.join("marketplace/bin").join(tag).join(target);
    fs::create_dir_all(&bin_dir).unwrap();
    let command = native_program(&bin_dir, "pi-rust-ext");
    fs::write(&command, binary).unwrap();
    let mut settings = read_json(&fixture.settings_path());
    let sources = settings["packages"].as_array_mut().unwrap();
    let names = ["subagents", "todo", "web-search"];
    for name in names {
        let package = agent.join("marketplace/packages").join(name);
        fs::create_dir_all(&package).unwrap();
        let manifest = json!({
            "name": format!("@pi-rust-extensions/{name}"), "version": "0.5.28",
            "pi": {"native": [{"command": command, "args": [name]}]},
            "piMarketplace": {"name": name, "tag": tag, "pinned": true, "target": target,
                "binary": "pi-rust-ext", "sha256": "0".repeat(64), "version": "0.5.28"}
        });
        write_json(&package.join("package.json"), &manifest);
        sources.push(json!(format!("marketplace:{name}@{tag}")));
    }
    write_json(&fixture.settings_path(), &settings);
    let settings = Arc::new(SettingsManager::create(cwd, agent, SettingsOptions { project_trusted: false }));

    for offline in [false, true] {
        let mut options = PackageManagerOptions::new(cwd, agent, settings.clone());
        options.offline = Some(offline);
        let manager = PackageManager::new(options);
        let mut options = ResourceLoaderOptions::new(cwd, agent);
        options.home = fixture.options.home.clone();
        options.project_trusted = false;
        options.no_context_files = true;
        options.package_resources = manager.resolve_package_resources(None).await.unwrap();
        assert!(manager.take_install_failures().is_empty());
        let mut loader = ResourceLoader::new(options);
        loader.reload();
        let entries = crate::extensions::load_entries(&loader.resources().extensions);
        for name in names {
            let id = format!("native:@pi-rust-extensions/{name}/{name}");
            assert!(entries.iter().any(|entry| entry.path == id && entry.resolved_path == command), "{id}");
        }
        assert!(entries.iter().any(|entry| entry.path == "native:hello/hello" && entry.resolved_path.is_file()));
    }
}

#[tokio::test]
async fn managed_plugins_require_their_explicit_install_command() {
    let fixture = Fixture::new();
    let project = fixture.create().await;
    let error = fixture.run(&["extensions", "install", path_arg(&project)]).await.failure();
    assert!(error.contains("plugin install") && error.contains("--trust"), "{error}");
    fixture.assert_uninstalled();
}

#[tokio::test]
async fn sealed_manifest_size_limit_preserves_the_previous_version() {
    let fixture = Fixture::new();
    let project = fixture.create().await;
    let binary = fixture.write_binary(FIRST_BINARY);
    fixture.run(&["plugin", "install", path_arg(&project), "--binary", path_arg(&binary), "--trust"]).await.success();

    set_version(&project, "0.2.0");
    let path = project.join("package.json");
    let mut manifest = read_json(&path);
    let link = "https://example.org/";
    manifest["homepage"] = json!(link);
    let length = serde_json::to_vec(&manifest).unwrap().len();
    manifest["homepage"] = json!(format!("{link}{}", "a".repeat(65_536 - length)));
    write_json(&path, &manifest);
    fixture.run(&["plugin", "validate", path_arg(&project)]).await.success();
    let error = fixture
        .run(&["plugin", "update", path_arg(&project), "--binary", path_arg(&binary), "--trust"])
        .await
        .failure();
    assert!(error.contains("manifest exceeds"), "{error}");
    fixture.assert_installed("0.1.0", FIRST_BINARY);
}
