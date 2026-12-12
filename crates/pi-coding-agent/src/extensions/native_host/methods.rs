mod process;
mod surfaces;
pub(in crate::extensions) mod web_search;
pub(super) use surfaces::Surfaces;

use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::registration::{can_login, register, required};
use super::{ExtensionRunner, Plugin, RpcError, lock};
use crate::extension_ui::{ExtensionMode, NotifyType};
use crate::extensions::ops;
use crate::extensions::values::HostValue;

fn arg_list(prefix: &[Value], args: Vec<Value>) -> Vec<HostValue> {
    prefix.iter().cloned().chain(args).map(HostValue::Json).collect()
}

fn sync(runner: &ExtensionRunner, method: &str, args: Vec<Value>) -> Result<Value, RpcError> {
    ops::dispatch_sync(runner, arg_list(&[json!(method)], args)).map(HostValue::into_json).map_err(internal)
}

pub(super) fn internal(error: impl ToString) -> RpcError {
    RpcError::new(-32603, error.to_string())
}

fn invalid(error: impl ToString) -> RpcError {
    RpcError::new(-32602, error.to_string())
}

fn take(params: &mut Value, key: &str) -> Value {
    params.as_object_mut().and_then(|object| object.remove(key)).unwrap_or_default()
}

pub(super) fn require_permission(plugin: &Plugin, permission: &str, method: &str) -> Result<(), RpcError> {
    if plugin.allows(permission) {
        Ok(())
    } else {
        Err(RpcError::new(-32003, format!("{method} requires the {permission} permission")))
    }
}

fn authorize(plugin: &Plugin, method: &str, params: &Value) -> Result<(), RpcError> {
    let permission = match method {
        "auth.getProviderAuth" | "auth.login" | "usage.get" => "providerCredentials",
        "pi.call" if plugin.permissions.is_some() => {
            return Err(RpcError::new(-32003, "pi.call is unavailable to managed native plugins"));
        }
        "event.context" => "session",
        "exec" => "subprocess",
        "llm.complete" => "network",
        "mcp.callTool" => "mcp",
        method if method.starts_with("session.") || method.starts_with("ctx.") => "session",
        method if method.starts_with("settings.") => "settings",
        _ => return Ok(()),
    };
    require_permission(plugin, permission, method)?;
    if permission == "settings"
        && (plugin.namespace.is_none() || params["namespace"].as_str() != plugin.namespace.as_deref())
    {
        return Err(RpcError::new(-32003, "Use the plugin's own settings namespace"));
    }
    Ok(())
}

fn session_op(runner: &ExtensionRunner, method: &str, args: Vec<Value>) -> Result<Value, RpcError> {
    sync(runner, method, std::iter::once(json!(0)).chain(args).collect())
}

fn read_ctx(runner: &ExtensionRunner, key: &str) -> Value {
    session_op(runner, &format!("ctx.{key}"), Vec::new()).unwrap_or(Value::Null)
}

fn read_manager(runner: &ExtensionRunner, key: &str) -> Value {
    session_op(runner, "session.read", vec![json!(key)]).unwrap_or(Value::Null)
}

fn model_json(mut value: Value) -> Value {
    let Some(value) = value.as_object_mut() else { return Value::Null };
    let keys = ["provider", "id", "name", "api", "baseUrl", "compat", "contextWindow", "maxTokens", "reasoning"];
    keys.into_iter().filter_map(|key| Some((key.to_string(), value.remove(key)?))).collect()
}

pub(super) fn footer(runner: &ExtensionRunner) -> Value {
    let ui = runner.bindings().ui;
    let mut footer = json!({"gitBranch":ui.footer_data("gitBranch")});
    for key in ["sessionStats", "runState"] {
        let value = ui.footer_data(key);
        if !value.is_null() {
            footer[key] = value;
        }
    }
    footer
}

pub(super) fn snapshot(runner: &ExtensionRunner, plugin: &Plugin) -> Value {
    let bindings = runner.bindings();
    let mode = bindings.mode;
    let (columns, rows) = bindings.ui.terminal_size();
    let registry = runner.registry();
    let flags = registry
        .flags
        .iter()
        .filter(|flag| flag.extension_path == plugin.path)
        .map(|flag| (flag.name.as_str(), flag.default.as_ref().unwrap_or(&Value::Null)))
        .collect::<BTreeMap<_, _>>();
    let flags = json!(flags);
    drop(registry);
    let scopes = read_ctx(runner, "scopedModels");
    let scoped: Vec<_> = scopes
        .as_array()
        .into_iter()
        .flatten()
        .map(|scope| {
            let mut model = json!({"provider":scope["model"]["provider"],"id":scope["model"]["id"]});
            if let Some(level) = scope.get("thinkingLevel") {
                model["thinkingLevel"] = json!(level);
            }
            model
        })
        .collect();
    json!({
        "cwd": runner.cwd(), "mode": mode.as_str(), "hasUI": mode.has_ui(),
        "model": model_json(read_ctx(runner, "model")), "scopedModels": scoped,
        "thinkingLevel": read_ctx(runner, "thinkingLevel"), "sessionId": read_manager(runner, "getSessionId"),
        "sessionName": read_manager(runner, "getSessionName"), "sessionFile": read_manager(runner, "getSessionFile"),
        "isIdle": read_ctx(runner, "isIdle").as_bool().unwrap_or(true), "isProjectTrusted": read_ctx(runner, "isProjectTrusted").as_bool().unwrap_or(false),
        "contextUsage": read_ctx(runner, "contextUsage"), "terminalWidth": (mode == ExtensionMode::Tui).then_some(columns),
        "terminalHeight": (mode == ExtensionMode::Tui && rows > 0).then_some(rows), "flags": flags,
        "footer": footer(runner),
    })
}

pub(super) fn log(runner: Option<&ExtensionRunner>, path: &str, line: &str) {
    if let Some(runner) = runner.filter(|runner| runner.mode() == ExtensionMode::Tui) {
        let (level, text) = line.split_once(':').map_or((None, line), |(prefix, rest)| match prefix {
            "debug" | "info" => (Some(NotifyType::Info), rest.trim_start()),
            "warn" => (Some(NotifyType::Warning), rest.trim_start()),
            "error" => (Some(NotifyType::Error), rest.trim_start()),
            _ => (None, line),
        });
        runner.bindings().ui.notify(&format!("[{path}] {text}"), level.or(Some(NotifyType::Warning)));
    } else {
        eprintln!("[{path}] {line}");
    }
}

async fn wait_for_context(runner: &ExtensionRunner, cancel: &CancellationToken) -> Result<(), RpcError> {
    let ready = &runner.native_host.ready;
    tokio::select! {
        () = cancel.cancelled() => Err(RpcError::new(-32800, "Context request cancelled")),
        result = tokio::time::timeout(Duration::from_secs(30), ready.cancelled()) => {
            result.map_err(|_| RpcError::new(-32002, "No event has reached this extension yet"))
        }
    }
}

pub(super) async fn dispatch(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    method: &str,
    mut p: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    authorize(plugin, method, &p)?;
    if let Some(group) = method.split_once('.').map(|(group, _)| group)
        && matches!(group, "register" | "provider" | "virtualModel")
    {
        register(runner, plugin, method, p)?;
        return Ok(Value::Null);
    }
    if matches!(
        method,
        "ui.getTheme"
            | "keybindings.get"
            | "tool.update"
            | "event.context"
            | "events.subscribe"
            | "events.unsubscribe"
            | "events.emit"
            | "flags.get"
            | "exec"
    ) {
        return immediate(runner, plugin, method, p, cancel).await;
    }
    if !matches!(
        method.split_once('.').map(|(group, _)| group),
        Some(
            "ui" | "ctx"
                | "session"
                | "auth"
                | "model"
                | "settings"
                | "tools"
                | "thinking"
                | "commands"
                | "llm"
                | "usage"
                | "mcp"
                | "pi"
        )
    ) {
        return Err(RpcError::new(-32601, format!("Unknown method {method}")));
    }
    wait_for_context(runner, &cancel).await?;
    if let Some(method) = method.strip_prefix("ui.") {
        return ui(runner, plugin, method, p, cancel).await;
    }
    match method {
        "ctx.compact" => {
            let session = runner.session().ok_or_else(|| internal("No session"))?;
            let result = session.compact(p["customInstructions"].as_str()).await.map_err(internal)?;
            Ok(crate::agent_session::compaction_result_json(&result))
        }
        "model.set" => {
            let model = find_model(runner, &mut p)?;
            if model.is_null() {
                return Ok(json!(false));
            }
            let model: pi_ai::Model = serde_json::from_value(model).map_err(invalid)?;
            let session = runner.session().ok_or_else(|| internal("No session"))?;
            if !session.model_runtime().has_configured_auth(&model.provider) {
                return Ok(json!(false));
            }
            session.set_model(model, true).await.map_err(internal)?;
            Ok(json!(true))
        }
        "llm.complete" => complete(runner, &p, cancel).await,
        "auth.login" => {
            let provider = required(&p, "provider")?;
            if !can_login(plugin, provider) {
                return Err(invalid("The plugin did not register this OAuth provider"));
            }
            if runner.mode() != ExtensionMode::Tui {
                return Err(RpcError::new(-32001, "This mode has no login dialog"));
            }
            runner.bindings().ui.login(provider).await.map(|logged_in| json!(logged_in)).map_err(internal)
        }
        "auth.getProviderAuth" | "usage.get" => {
            let op = if method == "usage.get" { "usage" } else { "providerAuth" };
            let args = ops::Args(arg_list(&[json!(0)], vec![take(&mut p, "provider"), take(&mut p, "refresh")]));
            super::super::ops_async::runtime_op(&runner.this(), runner.model_runtime().clone(), op, args)
                .await
                .map_err(internal)
        }
        "mcp.callTool" => {
            let signal = runner.next_id();
            lock(&runner.signals).insert(signal, cancel);
            let _guard = SignalGuard(runner, signal);
            let args = vec![
                take(&mut p, "server"),
                take(&mut p, "tool"),
                take(&mut p, "args"),
                json!({"signal":signal,"timeout":p["timeout"]}),
            ];
            let mut result = super::super::ops_async::mcp_call(&runner.this(), &ops::Args(arg_list(&[], args))).await;
            if let Some(error) = result["error"].as_str() {
                return Err(RpcError::new(result["code"].as_i64().unwrap_or(-32603), error));
            }
            Ok(take(&mut result, "result"))
        }
        "pi.call" => legacy_call(runner, &p).await,
        _ => actions(runner, method, p),
    }
}

struct SignalGuard<'a>(&'a ExtensionRunner, u64);

impl Drop for SignalGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.signals).remove(&self.1);
    }
}

async fn immediate(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    method: &str,
    mut p: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    match method {
        "exec" => return process::exec(runner.cwd(), &p, cancel).await,
        "ui.getTheme" => return sync(runner, "theme.current", Vec::new()),
        "keybindings.get" => {
            let bindings = super::super::ops_ui::keybindings();
            return Ok(key_texts(&bindings["definitions"], &p["ids"]));
        }
        "tool.update" => {
            let id = required(&p, "toolCallId")?;
            let key = lock(&plugin.tool_updates).get(id).copied();
            if let Some(key) = key {
                let mut partial = take(&mut p, "partial");
                if let Some(object) = partial.as_object_mut() {
                    object.entry("content").or_insert_with(|| json!([]));
                }
                sync(runner, "tool.update", vec![json!(key), partial])?;
            }
        }
        "event.context" => return super::events::boundary_context(runner, plugin, p["eventId"].as_u64()),
        "flags.get" => {
            return Ok(runner
                .registry()
                .flag(required(&p, "name")?)
                .and_then(|flag| flag.default.clone())
                .unwrap_or_default());
        }
        "events.subscribe" => {
            let channel = required(&p, "channel")?;
            let mut subscriptions = lock(&plugin.subscriptions);
            if subscriptions.len() == 128 && !subscriptions.contains(channel) {
                return Err(RpcError::new(-32000, "Plugin subscription limit reached"));
            }
            subscriptions.insert(channel.into());
        }
        "events.unsubscribe" => {
            lock(&plugin.subscriptions).remove(required(&p, "channel")?);
        }
        "events.emit" => {
            let channel = required(&p, "channel")?;
            for target in runner.native_host.plugins() {
                if lock(&target.subscriptions).contains(channel) {
                    target.notify("events.message", json!({"channel":channel,"data":p["data"]}));
                }
            }
        }
        _ => return Err(RpcError::new(-32601, format!("Unknown method {method}"))),
    }
    Ok(Value::Null)
}

fn key_texts(definitions: &Value, ids: &Value) -> Value {
    let wanted: Vec<&str> = match ids.as_array() {
        Some(ids) => ids.iter().filter_map(Value::as_str).collect(),
        None => definitions.as_object().into_iter().flat_map(|values| values.keys().map(String::as_str)).collect(),
    };
    wanted
        .into_iter()
        .map(|id| {
            let keys = definitions[id]["defaultKeys"].as_array().into_iter().flatten().filter_map(Value::as_str);
            let labels: Vec<_> = keys
                .map(|key| {
                    if cfg!(target_os = "macos") {
                        key.split('+')
                            .map(|key| if key.eq_ignore_ascii_case("alt") { "option" } else { key })
                            .collect::<Vec<_>>()
                            .join("+")
                    } else {
                        key.to_string()
                    }
                })
                .collect();
            (id, labels.join("/"))
        })
        .collect()
}

#[cfg(test)]
#[test]
fn native_key_texts_use_protocol_strings_and_include_unbound_ids() {
    let definitions = json!({
        "app.tools.expand": {"defaultKeys": ["ctrl+o", "shift+enter"]},
        "app.suspend": {"defaultKeys": []},
    });
    assert_eq!(
        key_texts(&definitions, &Value::Null),
        json!({"app.tools.expand":"ctrl+o/shift+enter","app.suspend":""})
    );
    assert_eq!(key_texts(&definitions, &json!(["unknown"])), json!({"unknown":""}));
}

fn actions(runner: &ExtensionRunner, method: &str, mut p: Value) -> Result<Value, RpcError> {
    let (op, args) = match method {
        "session.sendMessage" => {
            let options = json!({"deliverAs":p["deliverAs"],"triggerTurn":p["triggerTurn"]});
            let message = p.as_object_mut().ok_or_else(|| invalid("message must be an object"))?;
            message.remove("deliverAs");
            message.remove("triggerTurn");
            message.entry("display").or_insert(json!(true));
            ("action.sendMessage", vec![p, options])
        }
        "session.sendUserMessage" => {
            ("action.sendUserMessage", vec![take(&mut p, "content"), json!({"deliverAs":p["deliverAs"]})])
        }
        "session.appendEntry" => ("action.appendEntry", vec![take(&mut p, "customType"), take(&mut p, "data")]),
        "session.setName" => ("action.setSessionName", vec![take(&mut p, "name")]),
        "session.getName" => ("action.getSessionName", vec![]),
        "session.getEntries" => ("session.read", vec![json!("getEntries")]),
        "session.getBranch" => ("session.read", vec![json!("getBranch"), take(&mut p, "fromId")]),
        "model.get" => return Ok(model_json(read_ctx(runner, "model"))),
        "model.find" => return find_model(runner, &mut p).map(model_json),
        "thinking.get" => ("action.getThinkingLevel", vec![]),
        "thinking.set" => ("action.setThinkingLevel", vec![take(&mut p, "level")]),
        "tools.getActive" => ("action.getActiveTools", vec![]),
        "tools.getAll" => ("action.getAllTools", vec![]),
        "tools.setActive" => ("action.setActiveTools", vec![take(&mut p, "names")]),
        "commands.getAll" => ("action.getCommands", vec![]),
        "settings.get" => {
            return session_op(runner, "action.getSettings", vec![])
                .map(|mut settings| take(&mut settings, p["namespace"].as_str().unwrap_or_default()));
        }
        "settings.set" => {
            let scope = p["scope"].as_str().unwrap_or("global");
            if !matches!(scope, "global" | "project") {
                return Err(invalid("scope must be global or project"));
            }
            if scope == "project" && read_ctx(runner, "isProjectTrusted") != true {
                return Err(RpcError::new(-32003, "The project is not trusted"));
            }
            ("action.setSettings", vec![json!(scope), take(&mut p, "namespace"), take(&mut p, "value")])
        }
        "ctx.abort" => ("ctx.abort", vec![]),
        "ctx.isIdle" => ("ctx.isIdle", vec![]),
        "ctx.getContextUsage" => ("ctx.contextUsage", vec![]),
        "ctx.getContextBreakdown" => ("ctx.contextBreakdown", vec![]),
        "ctx.getSystemPrompt" => ("ctx.systemPrompt", vec![]),
        _ => return Err(RpcError::new(-32601, format!("Unknown method {method}"))),
    };
    session_op(runner, op, args)
}

fn find_model(runner: &ExtensionRunner, p: &mut Value) -> Result<Value, RpcError> {
    if !p["provider"].is_string() || !p["id"].is_string() {
        return Ok(Value::Null);
    }
    session_op(runner, "models.read", vec![json!("find"), take(p, "provider"), take(p, "id")])
}

async fn ui(
    runner: &ExtensionRunner,
    plugin: &Plugin,
    method: &str,
    mut p: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let bindings = runner.bindings();
    if matches!(method, "select" | "confirm" | "input" | "editor" | "custom") && !bindings.mode.has_ui() {
        return Err(RpcError::new(-32001, "pi has no UI in this mode"));
    }
    if matches!(method, "select" | "confirm" | "input" | "editor") {
        let title = p["title"].as_str().unwrap_or_default();
        let mut options = super::super::ops_ui::dialog_options(runner, &p);
        options.cancel = Some(cancel);
        let ui = bindings.ui;
        return Ok(match method {
            "select" => {
                let choices = Vec::<String>::deserialize(&p["options"]).unwrap_or_default();
                json!(ui.select(title, &choices, options).await)
            }
            "confirm" => json!(ui.confirm(title, p["message"].as_str().unwrap_or_default(), options).await),
            "input" => json!(ui.input(title, p["placeholder"].as_str(), options).await),
            _ => json!(ui.editor(title, p["prefill"].as_str(), options).await),
        });
    }
    if matches!(method, "setWidget" | "setFooter" | "custom" | "update" | "close") {
        return surfaces::handle(runner, plugin, method, &p, cancel).await;
    }
    let args = match method {
        "notify" => {
            vec![json!(0), json!(p["message"].as_str().unwrap_or_default()), take(&mut p, "type"), json!(plugin.path)]
        }
        "setStatus" => vec![json!(0), take(&mut p, "key"), take(&mut p, "text")],
        "setTitle" => vec![json!(0), take(&mut p, "title")],
        "setWorkingMessage" => vec![json!(0), take(&mut p, "message")],
        "setWorkingIndicator" | "setChatStyle" => vec![json!(0), p],
        "setWorkingVisible" => vec![json!(0), json!(p["visible"] != false)],
        "setHiddenThinkingLabel" => vec![json!(0), take(&mut p, "label")],
        "setEditorText" => vec![json!(0), json!(p["text"].as_str().unwrap_or_default())],
        "getEditorText" => vec![json!(0)],
        "writeTerminal" => vec![json!(0), json!(p["data"].as_str().unwrap_or_default()), p],
        _ => return Err(RpcError::new(-32601, format!("Unknown method ui.{method}"))),
    };
    sync(runner, &format!("ui.{method}"), args)
}

async fn legacy_call(runner: &ExtensionRunner, params: &Value) -> Result<Value, RpcError> {
    let method = required(params, "method")?;
    let args = params["args"].as_array().cloned().unwrap_or_default();
    match (params["target"].as_str(), method) {
        (Some("pi"), "getActiveTools" | "getAllTools" | "getCommands") => {
            session_op(runner, &format!("action.{method}"), args)
        }
        _ => Err(RpcError::new(-32601, "Migrate this pi.call operation to a named protocol method")),
    }
}

async fn complete(runner: &ExtensionRunner, params: &Value, cancel: CancellationToken) -> Result<Value, RpcError> {
    let session = runner.session().ok_or_else(|| internal("No session"))?;
    let runtime = session.model_runtime();
    let model = if let Some(name) = params["model"].as_str() {
        let (provider, id) = name.split_once('/').ok_or_else(|| invalid("model must be provider/id"))?;
        runtime.get_model(provider, id)
    } else {
        session.model()
    }
    .ok_or_else(|| invalid("No model is selected"))?;
    let headers = if params["headers"].is_null() {
        BTreeMap::new()
    } else {
        BTreeMap::<String, String>::deserialize(&params["headers"])
            .map_err(|_| invalid("headers must be an object of string values"))?
    };
    let auth = crate::agent_session::auth::request_auth(runtime, &model).await.map_err(internal)?;
    let mut options = super::super::convert::stream_options_from_json(params);
    options.cancel = cancel;
    crate::agent_session::auth::apply_request_settings(&mut options, &auth, session.settings());
    for (name, value) in headers {
        options.headers.retain(|key, _| !key.eq_ignore_ascii_case(&name));
        options.headers.insert(name, value);
    }
    let messages = if params["messages"].is_null() {
        vec![pi_ai::Message::user(params["prompt"].as_str().unwrap_or_default())]
    } else {
        Vec::deserialize(&params["messages"]).map_err(invalid)?
    };
    let context = pi_ai::Context {
        system_prompt: params["systemPrompt"].as_str().map(str::to_string),
        messages,
        ..Default::default()
    };
    let mut stream = pi_ai::stream(&auth.model, &context, options);
    while let Some(event) = stream.next().await {
        match event {
            pi_ai::AssistantMessageEvent::Done { message, .. } => {
                let text: String = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        pi_ai::ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                return Ok(json!({"message":message,"text":text}));
            }
            pi_ai::AssistantMessageEvent::Error { error, .. } => {
                return Err(internal(error.error_message.unwrap_or_else(|| "Completion failed".into())));
            }
            _ => {}
        }
    }
    Err(internal("Completion ended without a terminal event"))
}

pub(super) fn close_surfaces(runner: &ExtensionRunner, plugin: &Plugin) {
    surfaces::close_all(runner, plugin);
}
