mod offline_guard;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use pi_ai::auth::InMemoryCredentialStore;
use pi_ai::providers::faux::{FauxProvider, FauxResponse};
use pi_ai::{ContentBlock, Message, register_api_provider};
use pi_coding_agent::agent_session::{
    AgentSessionServices, CreateAgentSessionOptions, CreateServicesOptions, ResourceOptions, create_agent_session,
    create_agent_session_services,
};
use pi_coding_agent::app::AppOptions;
use pi_coding_agent::extension_ui::{DialogOptions, ExtensionMode, ExtensionUi, NotifyType, WidgetPlacement};
use pi_coding_agent::extensions::backend::ExtensionRuntime;
use pi_coding_agent::extensions::{ExtensionBindings, ExtensionError, LoadEntry, LoadOptions, load_extensions};
use pi_coding_agent::interactive::{InteractiveMode, InteractiveOptions};
use pi_coding_agent::packages::manifest::native_program;
use pi_coding_agent::resources::trust::ProjectTrustStore;
use pi_coding_agent::session::SessionManager;
use pi_coding_agent::settings::SettingsManager;
use pi_tui::testing::VirtualTerminal;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};

const FAUX_API: &str = "faux-native-profile";

#[derive(Default)]
struct RecordingUi(Mutex<Vec<(String, Option<NotifyType>)>>);

#[async_trait]
impl ExtensionUi for RecordingUi {
    async fn select(&self, _: &str, _: &[String], _: DialogOptions) -> Option<String> {
        None
    }

    async fn confirm(&self, _: &str, _: &str, _: DialogOptions) -> bool {
        false
    }

    async fn input(&self, _: &str, _: Option<&str>, _: DialogOptions) -> Option<String> {
        None
    }

    async fn editor(&self, _: &str, _: Option<&str>, _: DialogOptions) -> Option<String> {
        None
    }

    fn notify(&self, message: &str, kind: Option<NotifyType>) {
        self.0.lock().unwrap().push((message.to_owned(), kind));
    }

    fn set_status(&self, _: &str, _: Option<&str>) {}
    fn set_widget(&self, _: &str, _: Option<&[String]>, _: Option<WidgetPlacement>) {}
    fn set_title(&self, _: &str) {}
    fn set_editor_text(&self, _: &str) {}
}

async fn services(root: &Path, settings: Value) -> AgentSessionServices {
    services_for_api(root, settings, FAUX_API).await
}

async fn services_for_api(root: &Path, settings: Value, api: &str) -> AgentSessionServices {
    offline_guard::offline_process();
    let cwd = root.join("work");
    let agent_dir = root.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let models = json!({"providers": {"local": {
        "baseUrl": "http://unused", "api": api, "apiKey": "test-key",
        "models": [{"id": "tiny", "contextWindow": 128000, "maxTokens": 4000}]
    }}});
    std::fs::write(agent_dir.join("models.json"), models.to_string()).unwrap();
    let services = create_agent_session_services(CreateServicesOptions {
        settings: Some(Arc::new(SettingsManager::in_memory(settings))),
        credentials: Some(Arc::new(InMemoryCredentialStore::new(Default::default()))),
        credential_env: Some(offline_guard::credential_free_env()),
        resources: ResourceOptions {
            no_context_files: true,
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            home: Some(root.join("home")),
            ..ResourceOptions::default()
        },
        ..CreateServicesOptions::new(&cwd, &agent_dir)
    })
    .await;
    offline_guard::assert_models_loaded(&services);
    offline_guard::assert_credentials_hidden(&services);
    services
}

#[cfg(not(feature = "compatibility"))]
#[path = "native_profile/compact_v2.rs"]
mod compact_v2;
#[cfg(not(feature = "compatibility"))]
#[path = "native_profile/subagent_sessions.rs"]
mod subagent_sessions;

fn install_hello(root: &Path, executable: &Path) -> PathBuf {
    let bytes = std::fs::read(executable).expect("THISPI_TEST_HELLO must point to a readable hello executable");
    let mut hash = String::new();
    for byte in digest(&SHA256, &bytes).as_ref() {
        write!(hash, "{byte:02x}").unwrap();
    }
    let package = root.join("hello");
    let command = format!("bin/{hash}/hello");
    let destination = native_program(&package, &command);
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::copy(executable, destination).unwrap();
    let manifest = json!({
        "name": "hello", "version": "0.1.0", "description": "Greet by name", "author": "ThisPi", "license": "MIT",
        "pi": {"native": [{"command": command}], "plugin": {
            "schemaVersion": 1, "protocolVersion": 1, "minPiVersion": "0.12.45", "sdkVersion": "0.5.28",
            "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH), "sha256": hash,
            "capabilities": ["tools", "commands", "events"], "permissions": []
        }}
    });
    std::fs::write(package.join("package.json"), manifest.to_string()).unwrap();
    package
}

#[tokio::test]
#[ignore = "build examples/plugins/hello and set THISPI_TEST_HELLO to its executable"]
async fn sdk_hello_runs_and_shuts_down_in_native_profile() {
    let executable =
        std::env::var_os("THISPI_TEST_HELLO").expect("set THISPI_TEST_HELLO to the built hello executable");
    let root = tempfile::tempdir().unwrap();
    let package = install_hello(root.path(), Path::new(&executable));
    let provider = FauxProvider::new(vec![
        FauxResponse::tool_call("hello-call", "thispi_hello", json!({"name": "Ada"})),
        FauxResponse::text("done"),
    ]);
    register_api_provider(FAUX_API, provider.clone());
    let services =
        services(root.path(), json!({"defaultProvider": "local", "defaultModel": "tiny", "packages": [package]})).await;
    let loaded = load_extensions(
        &services,
        &LoadOptions {
            runtime: Some(ExtensionRuntime::Native),
            mode: Some(ExtensionMode::Tui),
            ..LoadOptions::default()
        },
    )
    .await;
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let runner = loaded.runner.expect("native extension host started");
    #[cfg(feature = "compatibility")]
    assert!(runner.backend().is_none(), "Native must not use a JavaScript backend");
    assert!(runner.registry().command("thispi-hello").is_some());

    let manager = SessionManager::create(&services.cwd, Some(&services.agent_dir.join("sessions")));
    let mut options = CreateAgentSessionOptions::new(services, manager);
    options.extensions = Some(Arc::clone(&runner));
    let created = create_agent_session(options).await.unwrap();
    assert!(created.extensions.is_some_and(|attached| Arc::ptr_eq(&attached, &runner)));
    let session = created.session;
    offline_guard::assert_faux_model(session.model().as_ref(), FAUX_API);

    let ui = Arc::new(RecordingUi::default());
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&errors);
    session
        .bind_extensions(ExtensionBindings {
            ui: ui.clone(),
            mode: ExtensionMode::Tui,
            on_error: Some(Arc::new(move |error: &ExtensionError| sink.lock().unwrap().push(error.clone()))),
            ..ExtensionBindings::default()
        })
        .await;
    assert!(session.active_tool_names().iter().any(|name| name == "thispi_hello"));
    tokio::time::timeout(Duration::from_secs(30), async {
        session.prompt("/thispi-hello Grace", Vec::new()).await.unwrap();
        let greeted =
            ui.0.lock()
                .unwrap()
                .iter()
                .any(|(message, kind)| message == "Hello, Grace!" && *kind == Some(NotifyType::Info));
        assert!(greeted, "hello slash command must notify the UI");
        assert!(provider.requests().is_empty(), "a slash command should not call the model");
        session.prompt("Greet Ada", Vec::new()).await.unwrap();
    })
    .await
    .expect("hello command and tool must finish");
    let result = session.messages().into_iter().find_map(|message| match message {
        Message::ToolResult(result) if result.tool_call_id == "hello-call" => Some(result),
        _ => None,
    });
    let result = result.expect("faux model's hello tool call must produce a tool result");
    assert_eq!(result.tool_name, "thispi_hello");
    assert!(!result.is_error);
    assert_eq!(result.content.iter().filter_map(ContentBlock::as_text).collect::<Vec<_>>(), ["Hello, Ada!"]);
    assert_eq!(provider.requests().len(), 2);

    tokio::time::timeout(Duration::from_secs(15), async {
        runner.emit(json!({"type": "session_shutdown", "reason": "quit"})).await;
        while runner.registry().command("thispi-hello").is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("protocol shutdown must close the plugin and remove its registrations");
    let errors = errors.lock().unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    session.dispose();
}

async fn render_package_changelog_startup(root: &Path, resumed: bool) -> String {
    let cwd = root.join("work");
    let agent_dir = root.join("agent");
    let mut manager = SessionManager::in_memory(&cwd);
    if resumed {
        manager.append_message(&Message::user("Previously saved message")).unwrap();
    }
    let runtime = Arc::new(
        offline_guard::app_runtime(
            AppOptions {
                agent_dir: agent_dir.clone(),
                credential_env: Some(offline_guard::credential_free_env()),
                credentials: Some(Arc::new(InMemoryCredentialStore::new(Default::default()))),
                bind_mode: Some(ExtensionMode::Tui),
                extension_runtime: Some(ExtensionRuntime::Native),
                ..AppOptions::default()
            },
            manager,
        )
        .await,
    );
    let terminal = VirtualTerminal::shared(100, 30);
    let mode = InteractiveMode::new(
        runtime.clone(),
        InteractiveOptions {
            terminal: Some(terminal.clone()),
            agent_dir: Some(agent_dir),
            skip_update_checks: true,
            ..InteractiveOptions::default()
        },
    );
    mode.init().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !mode.is_ready() {
            mode.run_once().await.unwrap();
        }
    })
    .await
    .expect("Native interactive extensions must finish binding");
    let runner = mode.current_session().extension_runner().unwrap();
    assert!(runner.registry().command("thispi-hello").is_some());
    mode.tui().render_now(true).unwrap();
    let output = terminal.borrow().writes();
    mode.stop(None);
    runtime.set_before_session_invalidate(None);
    tokio::time::timeout(Duration::from_secs(10), runtime.dispose())
        .await
        .expect("Native interactive extensions must shut down");
    output
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "build examples/plugins/hello and set THISPI_TEST_HELLO to its executable"]
async fn native_package_changelog_tracks_successful_packages_across_tui_launches() {
    offline_guard::offline_process();
    tokio::task::LocalSet::new()
        .run_until(async {
            let executable = std::env::var_os("THISPI_TEST_HELLO").unwrap();
            let root = tempfile::tempdir().unwrap();
            let package = install_hello(root.path(), Path::new(&executable));
            let manifest_path = package.join("package.json");
            let mut manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            let update_package = |manifest: &mut Value, version: &str, history: &str| {
                manifest["version"] = json!(version);
                std::fs::write(&manifest_path, manifest.to_string()).unwrap();
                std::fs::write(package.join("CHANGELOG.md"), history).unwrap();
            };
            update_package(&mut manifest, "1.0.0", "## [1.0.0]\nFirst release");
            let failed = root.path().join("failed");
            std::fs::create_dir(&failed).unwrap();
            let failed_manifest = json!({"name":"broken","version":"1.0.0","pi":{"native":[{
                "command":std::env::current_exe().unwrap(),"args":["--list"]
            }]}});
            std::fs::write(failed.join("package.json"), failed_manifest.to_string()).unwrap();
            std::fs::write(failed.join("CHANGELOG.md"), "## [1.0.0]\nBroken plugin").unwrap();
            std::fs::create_dir(root.path().join("agent")).unwrap();
            std::fs::create_dir(root.path().join("work")).unwrap();
            let settings_path = root.path().join("agent/settings.json");
            std::fs::write(&settings_path, json!({"packages":[package, failed]}).to_string()).unwrap();
            let settings = || serde_json::from_slice::<Value>(&std::fs::read(&settings_path).unwrap()).unwrap();
            let startup = render_package_changelog_startup(root.path(), false).await;
            assert!(!startup.contains("Extension Updates"), "{startup}");
            let seen = settings()["extensionChangelogVersions"].clone();
            let versions = seen.as_object().unwrap();
            assert_eq!(versions.values().collect::<Vec<_>>(), [&json!("1.0.0")]);

            update_package(&mut manifest, "1.1.0", "## [1.1.0]\nFresh extension notes\n\n## [1.0.0]\nFirst release");
            let startup = render_package_changelog_startup(root.path(), true).await;
            assert!(startup.contains("Previously saved message"), "{startup}");
            assert!(!startup.contains("Fresh extension notes"), "{startup}");
            assert_eq!(settings()["extensionChangelogVersions"], seen);
            let startup = render_package_changelog_startup(root.path(), false).await;
            assert!(startup.contains("Extension Updates") && startup.contains("Fresh extension notes"), "{startup}");
            assert!(!startup.contains("First release"), "{startup}");
            let startup = render_package_changelog_startup(root.path(), false).await;
            assert!(!startup.contains("Extension Updates"), "{startup}");

            let mut collapsed = settings();
            collapsed["collapseChangelog"] = json!(true);
            std::fs::write(&settings_path, collapsed.to_string()).unwrap();
            update_package(&mut manifest, "1.2.0", "## [1.2.0]\nAdditional extension notes");
            let startup = render_package_changelog_startup(root.path(), false).await;
            assert!(startup.contains("Updated hello to v1.2.0."), "{startup}");
            assert!(!startup.contains("Additional extension notes"), "{startup}");
        })
        .await;
}

#[tokio::test]
async fn native_profile_rejects_legacy_js_extensions() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join("legacy.js");
    std::fs::write(&legacy, "export default (pi) => pi.registerCommand('legacy', { handler: async () => {} });")
        .unwrap();
    let services = services(root.path(), json!({})).await;
    let loaded = load_extensions(
        &services,
        &LoadOptions {
            entries: Some(vec![LoadEntry::file(legacy)]),
            runtime: Some(ExtensionRuntime::Native),
            ..LoadOptions::default()
        },
    )
    .await;
    let runner = loaded.runner.expect("native extension host started");
    assert!(runner.registry().command("legacy").is_none());
    assert_eq!(loaded.diagnostics.len(), 1, "{:?}", loaded.diagnostics);
    let message = &loaded.diagnostics[0].message;
    assert!(message.contains("legacy.js") && message.contains("protocol v1"), "{message}");
    runner.shutdown();
}

#[tokio::test]
#[ignore = "build examples/plugins/hello and set THISPI_TEST_HELLO to its executable"]
async fn native_reload_checks_project_trust_before_starting_the_sdk_executable() {
    offline_guard::offline_process();
    let executable =
        std::env::var_os("THISPI_TEST_HELLO").expect("set THISPI_TEST_HELLO to the built hello executable");
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    let agent_dir = root.path().join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    let runtime = offline_guard::app_runtime(
        AppOptions {
            agent_dir: agent_dir.clone(),
            credential_env: Some(offline_guard::credential_free_env()),
            credentials: Some(Arc::new(InMemoryCredentialStore::new(Default::default()))),
            extension_runtime: Some(ExtensionRuntime::Native),
            ..AppOptions::default()
        },
        SessionManager::in_memory(&cwd),
    )
    .await;
    let session = runtime.session();
    assert!(!session.settings().is_project_trusted());

    let project = cwd.join(".pi");
    let package = install_hello(&project, Path::new(&executable));
    std::fs::write(project.join("settings.json"), json!({"packages": [package]}).to_string()).unwrap();
    let has_hello =
        || session.extension_runner().is_some_and(|runner| runner.registry().command("thispi-hello").is_some());
    session.reload_extensions().await.unwrap();
    assert!(!has_hello());

    ProjectTrustStore::new(&agent_dir).set(&cwd, Some(true)).unwrap();
    session.reload_extensions().await.unwrap();
    assert!(has_hello());
    runtime.dispose().await;
}
