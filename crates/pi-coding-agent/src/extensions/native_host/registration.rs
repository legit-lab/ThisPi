use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{ExtensionRunner, Plugin, RpcError, lock, methods};
use crate::extensions::registry::{CommandInfo, FlagInfo, Registry, ShortcutInfo, ToolDescriptor};

#[derive(Default)]
pub(super) struct Registrations {
    tools: Vec<ToolDescriptor>,
    commands: Vec<CommandInfo>,
    shortcuts: Vec<ShortcutInfo>,
    flags: Vec<FlagInfo>,
    pub events: HashSet<String>,
    pub context_events: Option<HashSet<String>>,
    pub triggers: Vec<String>,
    message_renderers: Vec<String>,
    entry_renderers: Vec<String>,
    tool_renderers: BTreeMap<String, Value>,
    expander: Option<Value>,
    providers: HashSet<String>,
    oauth: HashSet<String>,
    virtual_models: HashSet<(String, String)>,
}

impl Registrations {
    pub(super) fn append(&self, registry: &mut Registry) {
        registry.tools.extend(self.tools.iter().cloned());
        registry.commands.extend(self.commands.iter().cloned());
        registry.shortcuts.extend(self.shortcuts.iter().cloned());
        registry.flags.extend(self.flags.iter().cloned());
        registry.handlers.extend(self.events.iter().cloned());
        registry.message_renderers.extend(self.message_renderers.iter().cloned());
        registry.entry_renderers.extend(self.entry_renderers.iter().cloned());
        registry.tool_renderers += self.tool_renderers.len();
        registry.tool_result_expanders += usize::from(self.expander.is_some());
    }
}

pub(super) fn resolve_commands(commands: &mut [CommandInfo]) {
    let mut counts = BTreeMap::new();
    for command in commands.iter() {
        *counts.entry(command.name.as_str()).or_insert(0_u32) += 1;
    }
    let mut seen = BTreeMap::new();
    let mut taken = HashSet::new();
    let mut names = Vec::with_capacity(commands.len());
    for command in commands.iter() {
        let base = command.name.as_str();
        let occurrence = seen.entry(base).or_insert(0_u32);
        *occurrence += 1;
        let mut suffix = *occurrence;
        let mut name = if counts[base] > 1 { format!("{base}:{suffix}") } else { base.to_string() };
        while taken.contains(&name) {
            suffix += 1;
            name = format!("{}:{suffix}", command.name);
        }
        taken.insert(name.clone());
        names.push(name);
    }
    for (command, name) in commands.iter_mut().zip(names) {
        command.invocation_name = name;
    }
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(-32602, message)
}

pub(super) fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    value[key]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn upsert<T>(values: &mut Vec<T>, entry: T, same: impl Fn(&T, &T) -> bool) {
    if let Some(previous) = values.iter_mut().find(|value| same(value, &entry)) {
        *previous = entry;
    } else {
        values.push(entry);
    }
}

pub(super) fn initialize(runner: &ExtensionRunner, plugin: &Plugin, mut init: Value) -> Result<(), RpcError> {
    for (field, method) in [
        ("tools", "register.tool"),
        ("commands", "register.command"),
        ("shortcuts", "register.shortcut"),
        ("flags", "register.flag"),
        ("providers", "provider.register"),
        ("virtualModels", "virtualModel.register"),
        ("autocomplete", "register.autocomplete"),
        ("toolRenderers", "register.toolRenderer"),
    ] {
        if let Some(Value::Array(values)) = init.as_object_mut().and_then(|init| init.remove(field)) {
            for value in values {
                register(runner, plugin, method, value)?;
            }
        }
    }
    for (field, method) in
        [("messageRenderers", "register.messageRenderer"), ("entryRenderers", "register.entryRenderer")]
    {
        for custom_type in strings(&init[field]) {
            register(runner, plugin, method, json!({"customType":custom_type}))?;
        }
    }
    if !init["toolResultExpander"].is_null() {
        register(runner, plugin, "register.toolResultExpander", std::mem::take(&mut init["toolResultExpander"]))?;
    }
    register(runner, plugin, "register.events", init)
}

pub(super) fn register(runner: &ExtensionRunner, plugin: &Plugin, method: &str, value: Value) -> Result<(), RpcError> {
    if method.starts_with("provider.") || method.starts_with("virtualModel.") {
        return model_registration(runner, plugin, method, value);
    }
    let mut state = lock(&plugin.registrations);
    let name = |key| required(&value, key);
    match method {
        "register.tool" => {
            let name = name("name")?;
            let mut tool = ToolDescriptor::deserialize(&value).map_err(|error| invalid(error.to_string()))?;
            tool.label = value["label"].as_str().unwrap_or(name).into();
            if tool.parameters.is_null() {
                tool.parameters = json!({"type":"object","properties":{}});
            }
            tool.has_prepare_arguments = value["prepareArguments"] == true;
            tool.has_prepare_loadout = false;
            tool.has_reaches_tools = false;
            tool.has_render_call = value["renderCall"] == true;
            tool.has_render_result = value["renderResult"] == true;
            tool.source_info = plugin.source.clone();
            tool.extension_path = plugin.path.to_string();
            tool.native = None;
            upsert(&mut state.tools, tool, |left, right| left.name == right.name);
        }
        "register.command" => {
            let mut source = plugin.source.clone();
            source["path"] = json!(plugin.path);
            let command = CommandInfo {
                name: name("name")?.into(),
                invocation_name: String::new(),
                description: value["description"].as_str().map(str::to_string),
                source_info: source,
                has_completions: value["completions"] == true,
            };
            upsert(&mut state.commands, command, |left, right| left.name == right.name);
        }
        "register.shortcut" => {
            let shortcut = ShortcutInfo {
                shortcut: name("shortcut")?.into(),
                description: value["description"].as_str().map(str::to_string),
                extension_path: plugin.path.to_string(),
            };
            upsert(&mut state.shortcuts, shortcut, |left, right| left.shortcut.eq_ignore_ascii_case(&right.shortcut));
        }
        "register.flag" => {
            let kind = value["type"].as_str().unwrap_or("boolean");
            if !matches!(kind, "boolean" | "string") {
                return Err(invalid("Flag type must be boolean or string"));
            }
            let flag = FlagInfo {
                name: name("name")?.into(),
                kind: kind.into(),
                extension_path: plugin.path.to_string(),
                description: value["description"].as_str().map(str::to_string),
                default: value.get("default").cloned(),
            };
            upsert(&mut state.flags, flag, |left, right| left.name == right.name);
        }
        "register.events" => {
            let events = &value["events"];
            if !plugin.allows("providerCredentials")
                && strings(events).any(|event| matches!(event, "before_provider_headers" | "after_provider_response"))
            {
                return Err(RpcError::new(-32003, "Provider header events require providerCredentials"));
            }
            state.events.extend(strings(events).map(str::to_string));
            if value["contextEvents"].is_array() {
                state
                    .context_events
                    .get_or_insert_with(Default::default)
                    .extend(strings(&value["contextEvents"]).map(str::to_string));
            }
        }
        "register.autocomplete" => {
            for trigger in strings(&value["triggerCharacters"]).filter(|trigger| !trigger.is_empty()) {
                if !state.triggers.iter().any(|existing| existing == trigger) {
                    state.triggers.push(trigger.into());
                }
            }
        }
        "register.messageRenderer" => state.message_renderers.push(name("customType")?.into()),
        "register.entryRenderer" => state.entry_renderers.push(name("customType")?.into()),
        "register.toolRenderer" => {
            state.tool_renderers.insert(name("toolName")?.into(), value);
        }
        "register.toolResultExpander" => {
            name("detailsKey")?;
            state.expander = Some(value);
        }
        _ => return Err(RpcError::new(-32601, format!("Unknown method {method}"))),
    }
    drop(state);
    if plugin.active.load(std::sync::atomic::Ordering::Acquire) {
        runner.native_host.refresh_registry(runner);
    }
    Ok(())
}

fn model_registration(runner: &ExtensionRunner, plugin: &Plugin, method: &str, value: Value) -> Result<(), RpcError> {
    let _serial = lock(&runner.native_host.models);
    match method {
        "provider.register" => {
            methods::require_permission(plugin, "providerCredentials", method)?;
            let name = required(&value, "name")?;
            let mut state = lock(&plugin.registrations);
            if !state.providers.contains(name) && runner.provider_ids().iter().any(|existing| existing == name) {
                return Err(RpcError::new(-32003, "Provider belongs to another extension"));
            }
            let config = declarative_provider(&value["config"])?;
            let oauth = config["oauth"].is_object();
            runner.register_provider(name, config, &plugin.path).map_err(invalid)?;
            state.providers.insert(name.into());
            if oauth {
                state.oauth.insert(name.into());
            } else {
                state.oauth.remove(name);
            }
        }
        "provider.unregister" => {
            let name = required(&value, "name")?;
            let mut state = lock(&plugin.registrations);
            if !state.providers.remove(name) {
                return Err(RpcError::new(-32003, "Provider belongs to another extension"));
            }
            state.oauth.remove(name);
            runner.unregister_provider(name);
        }
        "virtualModel.register" => {
            let key = (required(&value, "provider")?.to_string(), required(&value, "id")?.to_string());
            let mut state = lock(&plugin.registrations);
            if !state.virtual_models.contains(&key) && runner.model_runtime().get_model(&key.0, &key.1).is_some() {
                return Err(invalid("Virtual model name is already registered"));
            }
            runner.register_virtual_model(value).map_err(invalid)?;
            state.virtual_models.insert(key);
        }
        "virtualModel.unregister" => {
            let key = (required(&value, "provider")?.to_string(), required(&value, "id")?.to_string());
            if !lock(&plugin.registrations).virtual_models.remove(&key) {
                return Err(RpcError::new(-32003, "Virtual model belongs to another extension"));
            }
            runner.unregister_virtual_model(&key.0, &key.1);
        }
        _ => return Err(RpcError::new(-32601, format!("Unknown method {method}"))),
    }
    Ok(())
}

fn declarative_provider(value: &Value) -> Result<Value, RpcError> {
    let mut fields = value.as_object().cloned().ok_or_else(|| invalid("config must be an object"))?;
    fields.retain(|key, _| {
        matches!(key.as_str(), "name" | "baseUrl" | "api" | "apiKey" | "headers" | "models" | "oauth" | "authHeader")
    });
    if let Some(oauth) = fields.get("oauth").filter(|value| !value.is_null()) {
        required(oauth, "builtin")?;
    }
    if fields.get("apiKey").is_some_and(command_value)
        || fields.get("headers").is_some_and(command_headers)
        || fields
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|model| command_headers(&model["headers"]))
    {
        return Err(RpcError::new(-32003, "Provider registrations cannot run credential commands"));
    }
    Ok(Value::Object(fields))
}

fn command_headers(value: &Value) -> bool {
    value.as_object().is_some_and(|headers| headers.values().any(command_value))
}

fn command_value(value: &Value) -> bool {
    value.as_str().is_some_and(pi_ai::auth::resolve_value::is_command_config_value)
}

#[cfg(test)]
#[test]
fn native_provider_blocks_command_values_in_credentials_and_headers() {
    for config in [
        json!({"apiKey":"!credential-helper"}),
        json!({"headers":{"Authorization":"!credential-helper"}}),
        json!({"models":[{"headers":{"Authorization":"!credential-helper"}}]}),
    ] {
        assert_eq!(declarative_provider(&config).unwrap_err().code, -32003);
    }
    let config = json!({"apiKey":"${MY_TEST_TOKEN}","headers":{"X-Test":"plain-value"}});
    assert_eq!(declarative_provider(&config).unwrap(), config);
}

pub(super) fn remove_models(runner: &ExtensionRunner, plugin: &Plugin) {
    let _serial = lock(&runner.native_host.models);
    let mut state = lock(&plugin.registrations);
    for provider in state.providers.drain() {
        runner.unregister_provider(&provider);
    }
    for (provider, id) in state.virtual_models.drain() {
        runner.unregister_virtual_model(&provider, &id);
    }
}

pub(super) fn can_login(plugin: &Plugin, provider: &str) -> bool {
    lock(&plugin.registrations).oauth.contains(provider)
}

fn argument(args: &[Value], index: usize) -> &Value {
    args.get(index).unwrap_or(&Value::Null)
}

fn tool_plugin(plugins: Vec<Arc<Plugin>>, name: &str) -> Option<Arc<Plugin>> {
    plugins.into_iter().rev().find(|plugin| lock(&plugin.registrations).tools.iter().any(|tool| tool.name == name))
}

pub(super) async fn call(runner: &ExtensionRunner, method: &str, args: &[Value]) -> Result<Value, RpcError> {
    let first = argument(args, 0).as_str().unwrap_or_default();
    let plugins = runner.native_host.plugins();
    match method {
        "setFlag" => {
            for plugin in &plugins {
                if let Some(flag) = lock(&plugin.registrations).flags.iter_mut().find(|flag| flag.name == first) {
                    flag.default = Some(argument(args, 1).clone());
                }
            }
            runner.native_host.refresh_registry(runner);
            Ok(Value::Null)
        }
        "flagValues" => {
            let registry = runner.registry();
            let flags = registry
                .flags
                .iter()
                .map(|flag| (flag.name.as_str(), flag.default.as_ref().unwrap_or(&Value::Null)))
                .collect::<BTreeMap<_, _>>();
            Ok(json!(flags))
        }
        "runCommand" | "commandCompletions" => {
            let command = runner.registry().command(first).cloned();
            let Some(command) = command else { return Ok(Value::Null) };
            let Some(plugin) = plugins.into_iter().find(|plugin| command.source_info["path"] == plugin.path) else {
                return Ok(Value::Null);
            };
            if method == "commandCompletions" {
                if !command.has_completions {
                    return Ok(Value::Null);
                }
                return plugin
                    .request(
                        "command.complete",
                        json!({"name":command.name,"prefix":argument(args,1)}),
                        Default::default(),
                    )
                    .await;
            }
            let params = json!({"name":command.name,"args":argument(args,1),"ctx":methods::snapshot(runner, &plugin)});
            if let Err(error) = plugin.request("command.run", params, Default::default()).await {
                plugin.report(runner, "command", error);
            }
            Ok(json!(true))
        }
        "runShortcut" => {
            let Some(plugin) = plugins.into_iter().find(|plugin| plugin.path == first) else {
                return Ok(json!(false));
            };
            let params = json!({"shortcut": argument(args,1), "ctx":methods::snapshot(runner, &plugin)});
            if let Err(error) = plugin.request("shortcut.run", params, Default::default()).await {
                plugin.report(runner, "shortcut", error);
            }
            Ok(json!(true))
        }
        "prepareArguments" | "executeTool" => {
            let Some(plugin) = tool_plugin(plugins, first) else {
                return Err(invalid("Native extension tool is unavailable"));
            };
            if method == "prepareArguments" {
                return plugin
                    .request("tool.prepare", json!({"name":first, "args":argument(args,1)}), Default::default())
                    .await;
            }
            execute(runner, &plugin, first, args).await
        }
        "route" => {
            let Some((provider, id)) = first.split_once('/') else {
                return Err(invalid("Invalid virtual model key"));
            };
            let key = (provider.to_string(), id.to_string());
            let Some(plugin) =
                plugins.into_iter().find(|plugin| lock(&plugin.registrations).virtual_models.contains(&key))
            else {
                return Err(invalid("Virtual model is unavailable"));
            };
            let mut request = argument(args, 1).clone();
            let cancel = runner.native_signal(request["signal"].as_u64());
            if let Some(object) = request.as_object_mut() {
                object.remove("signal");
            }
            let params =
                json!({"provider":provider,"id":id,"request":request,"ctx":methods::snapshot(runner, &plugin)});
            plugin.request("virtualModel.route", params, cancel).await
        }
        _ => render(plugins, method, first, argument(args, 1)).await,
    }
}

struct UpdateGuard<'a>(&'a Plugin, String);

impl Drop for UpdateGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.tool_updates).remove(&self.1);
    }
}

async fn execute(runner: &ExtensionRunner, plugin: &Plugin, name: &str, args: &[Value]) -> Result<Value, RpcError> {
    let id = argument(args, 1).as_str().unwrap_or_default();
    let cancel = runner.native_signal(argument(args, 3).as_u64());
    if let Some(key) = argument(args, 4).as_u64() {
        lock(&plugin.tool_updates).insert(id.into(), key);
    }
    let _cleanup = UpdateGuard(plugin, id.into());
    let params =
        json!({"toolCallId": id, "name": name, "params": argument(args,2), "ctx": methods::snapshot(runner, plugin)});
    let mut result = plugin.request("tool.execute", params, cancel).await?;
    if !result["content"].is_array()
        && let Some(object) = result.as_object_mut()
    {
        object.insert("content".into(), json!([]));
    }
    Ok(result)
}

async fn render(plugins: Vec<Arc<Plugin>>, method: &str, name: &str, params: &Value) -> Result<Value, RpcError> {
    for plugin in plugins.into_iter().rev() {
        let applicable = {
            let state = lock(&plugin.registrations);
            let tool = state.tools.iter().find(|tool| tool.name == name);
            let renderer = state.tool_renderers.get(name);
            let call = tool.is_some_and(|tool| tool.has_render_call)
                || renderer.is_some_and(|renderer| renderer["renderCall"] == true);
            let result = tool.is_some_and(|tool| tool.has_render_result)
                || renderer.is_some_and(|renderer| renderer["renderResult"] == true);
            let shell = tool
                .and_then(|tool| tool.render_shell.as_deref())
                .or_else(|| renderer.and_then(|renderer| renderer["renderShell"].as_str()));
            let rendered = if name == "render.toolResultExpanded" { &params["result"] } else { params };
            let expander = state.expander.as_ref().filter(|definition| {
                definition["enabled"] != false
                    && definition["detailsKey"].as_str().is_some_and(|key| rendered["details"].get(key).is_some())
            });
            match method {
                "toolRendererInfo" if call || result => return Ok(json!({"call":call,"result":result,"shell":shell})),
                "toolResultExpansion" if expander.is_some() => {
                    return Ok(
                        json!({"maxHeight": expander.and_then(|value| value["maxHeight"].as_u64()).unwrap_or(0)}),
                    );
                }
                "renderNative" => match name {
                    "render.message" => strings_contains(&state.message_renderers, &params["customType"]),
                    "render.entry" => strings_contains(&state.entry_renderers, &params["customType"]),
                    "render.toolResultExpanded" => expander.is_some(),
                    "render.toolCall" | "render.toolResult" => {
                        let name = params["toolName"].as_str().unwrap_or_default();
                        let own = state.tools.iter().find(|tool| tool.name == name);
                        let other = state.tool_renderers.get(name);
                        if params.get("args").is_some() {
                            own.is_some_and(|tool| tool.has_render_call)
                                || other.is_some_and(|renderer| renderer["renderCall"] == true)
                        } else {
                            own.is_some_and(|tool| tool.has_render_result)
                                || other.is_some_and(|renderer| renderer["renderResult"] == true)
                        }
                    }
                    _ => false,
                },
                _ => false,
            }
        };
        if applicable {
            return plugin.request(name, params.clone(), CancellationToken::new()).await;
        }
    }
    Ok(Value::Null)
}

fn strings_contains(haystack: &[String], wanted: &Value) -> bool {
    haystack.iter().any(|value| wanted == value)
}
