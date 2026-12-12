//! Host for protocol v1 executable extensions.

mod events;
pub(super) use methods::web_search::search;
mod methods;
mod registration;
mod render;

pub(super) use render::render_component;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::{CancellationToken, DropGuard};

use self::registration::Registrations;
use super::loader::LoadEntry;
use super::native_transport::{Handler, Log, Peer, RpcError};
use super::registry::{LoadedExtension, Registry};
use super::runner::{ExtensionError, ExtensionLoadError, ExtensionRunner};
use super::values::HostError;
use crate::agent_session::lock;

#[derive(Default)]
pub(super) struct NativeHost {
    plugins: Mutex<Vec<Arc<Plugin>>>,
    models: Mutex<()>,
    registry_update: Mutex<()>,
    ready: CancellationToken,
}

struct Plugin {
    path: String,
    source: Value,
    permissions: Option<HashSet<String>>,
    namespace: Option<String>,
    active: AtomicBool,
    peer: OnceLock<Peer>,
    lifetime: CancellationToken,
    _cancel_on_drop: DropGuard,
    registrations: Mutex<Registrations>,
    subscriptions: Mutex<HashSet<String>>,
    tool_updates: Mutex<HashMap<String, u64>>,
    boundaries: Mutex<HashMap<u64, Boundary>>,
    surfaces: methods::Surfaces,
    stopping: AtomicBool,
}

struct Boundary {
    kind: String,
    drafts: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    permissions: Option<HashSet<String>>,
    plugin_id: Option<String>,
}

impl Plugin {
    fn peer(&self) -> Result<&Peer, RpcError> {
        self.peer.get().ok_or_else(|| RpcError::new(-32603, "Native extension connection is starting"))
    }

    async fn request(&self, method: &str, params: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        let timeout = match method {
            "initialize" => 10_000,
            "tool.execute" | "command.run" => 300_000,
            "tool.prepare" | "autocomplete.suggest" => 1_500,
            "command.complete" => 5_000,
            "event" if params["name"] == "session_shutdown" => 2_000,
            _ if method.starts_with("render.") => 5_000,
            _ => 30_000,
        };
        self.peer()?.request(method, params, Duration::from_millis(timeout), cancel).await
    }

    fn notify(&self, method: &str, params: Value) {
        if let Err(error) = self.peer().and_then(|peer| peer.notify(method, params)) {
            eprintln!("[{}] {method}: {error}", self.path);
        }
    }

    fn allows(&self, permission: &str) -> bool {
        match &self.permissions {
            Some(permissions) => permissions.contains(permission),
            None => matches!(permission, "session" | "subprocess" | "mcp" | "network"),
        }
    }

    fn report(&self, runner: &ExtensionRunner, event: &str, error: impl ToString) {
        runner.emit_error(ExtensionError {
            extension_path: self.path.to_string(),
            event: event.into(),
            error: error.to_string(),
            stack: None,
        });
    }
}

impl NativeHost {
    pub(super) async fn load(&self, runner: &ExtensionRunner, entries: &[LoadEntry]) -> Vec<ExtensionLoadError> {
        let outcomes = futures::future::join_all(entries.iter().map(|entry| self.spawn_and_init(runner, entry))).await;
        let mut errors = Vec::new();
        let mut loaded_any = false;
        for (entry, outcome) in entries.iter().zip(outcomes) {
            match outcome {
                Ok((plugin, peer)) => {
                    plugin.active.store(true, Ordering::Release);
                    lock(&self.plugins).push(Arc::clone(&plugin));
                    loaded_any = true;
                    let (weak_runner, weak_plugin) = (runner.weak(), Arc::downgrade(&plugin));
                    let lifetime = plugin.lifetime.clone();
                    tokio::spawn(async move {
                        tokio::select! { () = lifetime.cancelled() => return, () = peer.closed() => {} }
                        let (Some(runner), Some(plugin)) = (weak_runner.upgrade(), weak_plugin.upgrade()) else {
                            return;
                        };
                        settle(&runner, &plugin);
                    });
                }
                Err(error) => {
                    errors.push(ExtensionLoadError { path: entry.path.to_string(), error: format!("{error:#}") });
                }
            }
        }
        if loaded_any {
            self.refresh_registry(runner);
        }
        errors
    }

    async fn spawn_and_init(&self, runner: &ExtensionRunner, entry: &LoadEntry) -> anyhow::Result<(Arc<Plugin>, Peer)> {
        let native = entry.native.as_ref().ok_or_else(|| anyhow::anyhow!(
            "Native ThisPi loads executable extensions. Migrate this JavaScript or TypeScript extension to protocol v1."
        ))?;
        let spec = Spec::deserialize(native)?;
        crate::packages::manifest::validate_native_program(&entry.resolved_path)?;
        let mut command = Command::new(&entry.resolved_path);
        command.args(&spec.args).current_dir(runner.cwd()).env_clear();
        let inherited = pi_ai::env::process_env();
        command.envs(inherited.iter().chain(&spec.env).filter(|(key, _)| runtime_env(key)));
        command.env("PI_CODING_AGENT_DIR", runner.agent_dir());
        let lifetime = CancellationToken::new();
        let plugin = Arc::new(Plugin {
            path: entry.path.to_string(),
            source: std::mem::take(&mut entry.to_json()["sourceInfo"]),
            permissions: spec.permissions,
            namespace: spec.plugin_id.map(|id| format!("pi-plugin-{id}")),
            active: AtomicBool::new(false),
            peer: OnceLock::new(),
            _cancel_on_drop: lifetime.clone().drop_guard(),
            lifetime,
            registrations: Mutex::default(),
            subscriptions: Mutex::default(),
            tool_updates: Mutex::default(),
            boundaries: Mutex::default(),
            surfaces: Mutex::default(),
            stopping: AtomicBool::new(false),
        });
        let (weak_runner, weak_plugin) = (runner.weak(), Arc::downgrade(&plugin));
        let handler: Handler = Arc::new(move |method, params, cancel| {
            let (runner, plugin) = (weak_runner.upgrade(), weak_plugin.upgrade());
            Box::pin(async move {
                let (Some(runner), Some(plugin)) = (runner, plugin) else {
                    return Err(RpcError::new(-32603, "Extension host closed"));
                };
                methods::dispatch(&runner, &plugin, &method, params, cancel).await
            })
        });
        let path = plugin.path.to_string();
        let weak = runner.weak();
        let log: Log = Arc::new(move |line| methods::log(weak.upgrade().as_deref(), &path, line));
        let peer = Peer::spawn(command, handler, log)?;
        plugin.peer.set(peer.clone()).map_err(|_| anyhow::anyhow!("Native extension already connected"))?;
        if let Err(error) = initialize(runner, &plugin).await {
            peer.terminate();
            peer.closed().await;
            registration::remove_models(runner, &plugin);
            return Err(error);
        }
        Ok((plugin, peer))
    }

    fn plugins(&self) -> Vec<Arc<Plugin>> {
        lock(&self.plugins).iter().filter(|plugin| plugin.active.load(Ordering::Acquire)).cloned().collect()
    }

    pub(super) fn refresh_registry(&self, runner: &ExtensionRunner) {
        let _update = lock(&self.registry_update);
        let mut registry = Registry::default();
        for extension in lock(&runner.inline).iter() {
            let path = super::inline_path(extension.as_ref());
            registry.handlers.extend(extension.events());
            registry.extensions.push(LoadedExtension {
                source_info: json!({"path":path,"source":"local","scope":"temporary","origin":"top-level"}),
                path,
            });
        }
        registry.handlers.extend([String::from("session_start"), String::from("session_shutdown")]);
        for plugin in self.plugins() {
            registry
                .extensions
                .push(LoadedExtension { path: plugin.path.to_string(), source_info: Value::clone(&plugin.source) });
            lock(&plugin.registrations).append(&mut registry);
        }
        registration::resolve_commands(&mut registry.commands);
        runner.set_registry(registry);
    }

    pub(super) fn close(&self) {
        for plugin in std::mem::take(&mut *lock(&self.plugins)) {
            plugin.stopping.store(true, Ordering::Release);
            plugin.lifetime.cancel();
            if let Ok(peer) = plugin.peer() {
                peer.terminate();
            }
        }
    }

    async fn shutdown(&self, runner: &ExtensionRunner) {
        let plugins = self.plugins();
        futures::future::join_all(plugins.iter().map(|plugin| async {
            plugin.stopping.store(true, Ordering::Release);
            if let Ok(peer) = plugin.peer() {
                peer.shutdown().await;
            }
            settle(runner, plugin);
        }))
        .await;
    }

    pub(super) fn triggers(&self) -> Vec<String> {
        let mut triggers = Vec::new();
        for plugin in self.plugins() {
            triggers.extend(lock(&plugin.registrations).triggers.iter().cloned());
        }
        triggers
    }

    pub(super) async fn suggest(&self, token: &str, params: Value) -> Value {
        for plugin in self.plugins().iter().rev() {
            let matches = lock(&plugin.registrations).triggers.iter().any(|trigger| token.starts_with(trigger));
            if matches
                && let Ok(result) =
                    plugin.request("autocomplete.suggest", params.clone(), CancellationToken::new()).await
                && !result.is_null()
            {
                return result;
            }
        }
        Value::Null
    }

    pub(super) async fn call(
        &self,
        runner: &ExtensionRunner,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value, HostError> {
        match method {
            "bind" | "bindModels" | "invalidate" => Ok(Value::Null),
            "setFlag"
            | "flagValues"
            | "runCommand"
            | "commandCompletions"
            | "runShortcut"
            | "prepareArguments"
            | "executeTool"
            | "route"
            | "toolRendererInfo"
            | "toolResultExpansion"
            | "renderNative" => {
                registration::call(runner, method, &args).await.map_err(|error| HostError::new(error.message))
            }
            method if method.starts_with("emit") => events::call(runner, method, args).await,
            _ => Err(HostError::new(format!("{method} is unavailable in the Native extension host"))),
        }
    }
}

fn settle(runner: &ExtensionRunner, plugin: &Plugin) {
    if plugin.active.swap(false, Ordering::AcqRel) {
        methods::close_surfaces(runner, plugin);
        registration::remove_models(runner, plugin);
        if !plugin.stopping.load(Ordering::Acquire) {
            plugin.report(runner, "process", "Native extension exited");
        }
    }
    runner.native_host.refresh_registry(runner);
}

fn runtime_env(key: &str) -> bool {
    let insensitive;
    let key = if cfg!(windows) {
        insensitive = key.to_ascii_uppercase();
        insensitive.as_str()
    } else {
        key
    };
    matches!(
        key,
        "PATH"
            | "TMP"
            | "TEMP"
            | "TMPDIR"
            | "LANG"
            | "LANGUAGE"
            | "LC_ALL"
            | "LC_COLLATE"
            | "LC_CTYPE"
            | "LC_MESSAGES"
            | "LC_MONETARY"
            | "LC_NUMERIC"
            | "LC_TIME"
            | "PI_EXT_LOG"
    ) || (cfg!(windows) && matches!(key, "SYSTEMROOT" | "WINDIR"))
}

async fn initialize(runner: &ExtensionRunner, plugin: &Plugin) -> anyhow::Result<()> {
    let mode = runner.load_mode().unwrap_or_else(|| runner.mode());
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        os => os,
    };
    let params = json!({
        "protocolVersion": 1, "piVersion": env!("CARGO_PKG_VERSION"), "cwd": runner.cwd(),
        "agentDir": runner.agent_dir(), "extensionPath": plugin.path, "platform": platform,
        "mode": mode.as_str(), "hasUI": mode.has_ui(), "flags": {},
        "features": ["toolRenderers", "ui.getTheme", "theme_changed", "ui.working", "ui.chatStyle", "contextEntries",
            "toolResultExpander", "providerAuth", "contextEvents", "compactionInstructions"],
    });
    let init = plugin.request("initialize", params, CancellationToken::new()).await?;
    anyhow::ensure!(
        init["protocolVersion"].as_u64() == Some(1),
        "native extension speaks protocol {}; pi speaks 1..1",
        init["protocolVersion"]
    );
    registration::initialize(runner, plugin, init)?;
    plugin.peer()?.notify("initialized", json!({}))?;
    Ok(())
}
