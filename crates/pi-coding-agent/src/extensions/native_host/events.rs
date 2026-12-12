use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Boundary, ExtensionRunner, Plugin, RpcError, lock, methods};
use crate::extension_ui::ExtensionMode;
use crate::extensions::inline::{InlineExtension, inline_path};
use crate::extensions::values::HostError;

enum Handler {
    Plugin(Arc<Plugin>),
    Inline(Arc<dyn InlineExtension>),
}

impl Handler {
    fn path(&self) -> String {
        match self {
            Self::Plugin(plugin) => plugin.path.to_string(),
            Self::Inline(extension) => inline_path(extension.as_ref()),
        }
    }

    async fn call(&self, runner: &ExtensionRunner, kind: &str, event: &mut Value) -> Result<Value, HostError> {
        match self {
            Self::Inline(ext) => Ok(ext.on_event(event.clone(), runner.session()).await.unwrap_or_default()),
            Self::Plugin(plugin) => {
                forward(runner, plugin, kind, event).await.map_err(|failure| HostError::new(failure.message))
            }
        }
    }
}

fn handlers(runner: &ExtensionRunner, kind: &str) -> Vec<Handler> {
    let inline: Vec<_> = lock(&runner.inline)
        .iter()
        .filter(|ext| ext.events().iter().any(|event| event == kind))
        .cloned()
        .map(Handler::Inline)
        .collect();
    inline
        .into_iter()
        .chain(
            runner
                .native_host
                .plugins()
                .into_iter()
                .filter(|plugin| lock(&plugin.registrations).events.contains(kind))
                .map(Handler::Plugin),
        )
        .collect()
}

fn boundary(kind: &str) -> bool {
    matches!(kind, "turn_end" | "agent_before_settle")
}

pub(super) fn boundary_context(runner: &ExtensionRunner, plugin: &Plugin, id: Option<u64>) -> Result<Value, RpcError> {
    let boundaries = lock(&plugin.boundaries);
    let boundary = id
        .and_then(|id| boundaries.get(&id))
        .ok_or_else(|| RpcError::new(-32602, "No boundary event is in progress"))?;
    context(runner, &boundary.kind, &boundary.drafts)
}

fn context(runner: &ExtensionRunner, kind: &str, entries: &Value) -> Result<Value, RpcError> {
    let session = runner.session().ok_or_else(|| methods::internal("No session"))?;
    let plan = session.boundary_plan(kind, entries).map_err(methods::internal)?;
    let manager = session.session_manager();
    let drafts: HashMap<_, _> = plan["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry)))
        .collect();
    let projected: Vec<_> = plan["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?;
            let source = drafts
                .get(id)
                .and_then(|entry| entry.as_object())
                .or_else(|| manager.get_entry(id).map(|entry| entry.raw()))?;
            let messages = entry.get("messages").and_then(Value::as_array);
            let messages: Vec<_> = match messages {
                Some(messages) => messages.iter().collect(),
                None => source.get("message").into_iter().collect(),
            };
            Some(json!({"sourceEntry":source,"messages":messages}))
        })
        .collect();
    let messages: Vec<_> =
        projected.iter().flat_map(|entry| entry["messages"].as_array().into_iter().flatten()).collect();
    let converted: HashMap<_, _> = plan["llm"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry[0].as_u64()?, &entry[1])))
        .collect();
    let llm: Vec<_> = messages
        .iter()
        .enumerate()
        .map(|(position, message)| converted.get(&(position as u64)).copied().unwrap_or(message))
        .filter(|message| !message.is_null())
        .collect();
    Ok(
        json!({"contextEntries":projected,"contextMessages":messages,"llmMessages":llm,"pendingMessages":plan["pendingMessages"],"canContinue":plan["canContinue"]}),
    )
}

struct BoundaryGuard<'a>(&'a Plugin, Option<u64>);

impl Drop for BoundaryGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.1 {
            lock(&self.0.boundaries).remove(&id);
        }
    }
}

async fn forward(runner: &ExtensionRunner, plugin: &Plugin, kind: &str, event: &mut Value) -> Result<Value, RpcError> {
    let mut seen = event.clone();
    let cancel = runner.native_signal(seen["signal"].as_u64());
    if let Some(object) = seen.as_object_mut() {
        object.remove("signal");
    }
    let id = if boundary(kind) {
        let drafts = event["entries"].clone();
        let wants = lock(&plugin.registrations).context_events.as_ref().is_none_or(|events| events.contains(kind));
        if wants && plugin.allows("session") {
            seen["context"] = context(runner, kind, &drafts)?;
        }
        let id = runner.next_id();
        lock(&plugin.boundaries).insert(id, Boundary { kind: kind.into(), drafts });
        Some(id)
    } else {
        None
    };
    let _cleanup = BoundaryGuard(plugin, id);
    let mut params = json!({"name":kind,"event":seen,"ctx":methods::snapshot(runner,plugin)});
    if let Some(id) = id {
        params["eventId"] = json!(id);
    }
    let reply = plugin.request("event", params, cancel).await?;
    let Value::Object(mut reply) = reply else { return Ok(Value::Null) };
    let patched = if let Some(Value::Object(patch)) = reply.remove("patch") {
        merge_objects(event, patch);
        true
    } else {
        false
    };
    if let Some(result) = reply.remove("result").filter(|value| !value.is_null()) {
        return Ok(result);
    }
    if !patched {
        return Ok(Value::Null);
    }
    Ok(match kind {
        "tool_result" => select(event, &["content", "details", "structuredContent", "isError", "usage"]),
        "message_end" => select(event, &["message"]),
        "context" | "context_with_system" => select(event, &["messages"]),
        _ => Value::Null,
    })
}

fn merge_objects(target: &mut Value, patch: Map<String, Value>) {
    if !target.is_object() {
        *target = json!({});
    }
    let Some(object) = target.as_object_mut() else { return };
    for (key, value) in patch {
        match value {
            Value::Null => {
                object.remove(&key);
            }
            Value::Object(patch) => merge_objects(object.entry(key).or_insert(Value::Null), patch),
            value => {
                object.insert(key, value);
            }
        }
    }
}

fn select(event: &Value, keys: &[&str]) -> Value {
    keys.iter().filter_map(|key| Some((key.to_string(), event.get(key)?.clone()))).collect()
}

fn event_arg(args: &mut [Value], index: usize) -> Value {
    args.get_mut(index).map(std::mem::take).unwrap_or_default()
}

fn event_for(runner: &ExtensionRunner, method: &str, args: &mut [Value]) -> Value {
    let mut first = event_arg(args, 0);
    match method {
        "emitBeforeProviderHeaders" => json!({"type":"before_provider_headers","headers":first}),
        "emitBeforeProviderRequest" => json!({"type":"before_provider_request","payload":first}),
        "emitBeforeProviderAuth" => {
            first["type"] = json!("before_provider_auth");
            first
        }
        "emitProjectTrust" => json!({"type":"project_trust","cwd":first}),
        "emitInput" => {
            json!({"type":"input","text":first,"images":event_arg(args,1),"source":event_arg(args,2),"streamingBehavior":event_arg(args,3)})
        }
        "emitBeforeAgentStart" => {
            let options = event_arg(args, 1);
            let prompt = crate::extensions::convert::prompt_options_from_json(&options, runner.cwd());
            first["type"] = json!("before_agent_start");
            first["systemPrompt"] = json!(crate::system_prompt::render_system_prompt(&prompt).unwrap_or_default());
            first["systemPromptOptions"] = options;
            first
        }
        "emitResourcesDiscover" => json!({"type":"resources_discover","cwd":first,"reason":event_arg(args,1)}),
        "emitBoundary" => {
            first["entries"] = json!([]);
            first["continue"] = json!(false);
            first
        }
        _ => first,
    }
}

pub(super) async fn call(runner: &ExtensionRunner, method: &str, mut args: Vec<Value>) -> Result<Value, HostError> {
    if method == "emitContext" {
        return Ok(emit_context(runner, event_arg(&mut args, 0)).await);
    }
    let mut event = event_for(runner, method, &mut args);
    let kind = event["type"].as_str().unwrap_or_default().to_string();
    if kind == "session_start" || kind == "project_trust" {
        runner.native_host.ready.cancel();
        if kind == "session_start" {
            start_watchers(runner);
        }
    }
    let mut state = Results::default();
    for handler in handlers(runner, &kind) {
        match handler.call(runner, &kind, &mut event).await {
            Ok(answer) => {
                if state.apply(&kind, &handler.path(), &mut event, answer) {
                    break;
                }
            }
            Err(error) if matches!(kind.as_str(), "tool_call" | "user_bash") => return Err(error),
            Err(error) => {
                let path = handler.path();
                if kind == "project_trust" {
                    state.errors.push(json!({"extensionPath":path,"error":error.message}));
                } else {
                    report(runner, path, &kind, error.message);
                }
            }
        }
    }
    if kind == "session_shutdown" {
        runner.native_host.shutdown(runner).await;
    }
    if method == "emitBoundary" {
        let valid = runner.session().is_some_and(|session| match session.boundary_check(&event["entries"]) {
            Ok(()) => true,
            Err(error) => {
                report(runner, "<native>".into(), &kind, format!("Invalid boundary entries: {error}"));
                false
            }
        });
        return Ok(if valid {
            json!({"entries":event["entries"],"continue":event["continue"],"valid":true})
        } else {
            json!({"entries":[],"continue":false,"valid":false})
        });
    }
    Ok(state.finish(&kind, event))
}

#[derive(Default)]
struct Results {
    answer: Value,
    changed: bool,
    messages: Vec<Value>,
    errors: Vec<Value>,
    text: Vec<String>,
    resources: Map<String, Value>,
}

impl Results {
    fn apply(&mut self, kind: &str, path: &str, event: &mut Value, mut answer: Value) -> bool {
        if answer.is_null() {
            return false;
        }
        match kind {
            "tool_call" => {
                self.answer = json!({"block":answer["block"] == true,"reason":answer["reason"],"input":event["input"]});
                if answer["block"] == true {
                    self.answer["extensionPath"] = json!(path);
                    return true;
                }
            }
            "tool_result" => {
                if answer.get("content").is_some()
                    && answer.get("structuredContent").is_none()
                    && let Some(object) = event.as_object_mut()
                {
                    object.remove("structuredContent");
                }
                for key in ["content", "details", "structuredContent", "isError", "usage"] {
                    if let Some(value) = answer.get_mut(key) {
                        event[key] = std::mem::take(value);
                        self.changed = true;
                    }
                }
            }
            "message_end" => {
                if answer["message"].is_object() && answer["message"]["role"] == event["message"]["role"] {
                    event["message"] = std::mem::take(&mut answer["message"]);
                    self.changed = true;
                }
            }
            "message_display" => {
                if answer["text"].is_string() {
                    event["delta"] = answer["text"].clone();
                    event["text"] = std::mem::take(&mut answer["text"]);
                    self.changed = true;
                }
            }
            "before_agent_start" => {
                if answer["message"].is_object() {
                    self.messages.push(std::mem::take(&mut answer["message"]));
                }
                if answer["systemPrompt"].is_string() {
                    event["systemPrompt"] = answer["systemPrompt"].clone();
                    event["systemPromptOptions"]["forceSystemPrompt"] = std::mem::take(&mut answer["systemPrompt"]);
                }
            }
            "before_provider_request" => event["payload"] = answer,
            "before_provider_auth" if answer["authProvider"].as_str().is_some_and(|name| !name.is_empty()) => {
                self.answer = answer;
                return true;
            }
            "input" => match answer["action"].as_str() {
                Some("handled") => {
                    self.answer = answer;
                    return true;
                }
                Some("transform") if answer["text"].is_string() => {
                    event["text"] = std::mem::take(&mut answer["text"]);
                    if !answer["images"].is_null() {
                        event["images"] = std::mem::take(&mut answer["images"]);
                    }
                    self.changed = true;
                }
                _ => {}
            },
            "turn_end" | "agent_before_settle" => {
                for key in ["entries", "continue"] {
                    if let Some(value) = answer.get_mut(key) {
                        event[key] = std::mem::take(value);
                    }
                }
            }
            "session_before_switch" | "session_before_fork" | "session_before_tree" | "session_before_compact" => {
                if kind == "session_before_compact"
                    && answer.get("compaction").is_none()
                    && answer.get("customInstructions").is_some()
                    && self.answer.get("compaction").is_some()
                {
                    answer["compaction"] = std::mem::take(&mut self.answer["compaction"]);
                }
                self.answer = answer;
                return self.answer["cancel"] == true;
            }
            "resources_discover" => self.resources(path, &mut answer),
            "cache_warming_decision" => {
                if let Some(value) = answer.get_mut("action") {
                    event["action"] = std::mem::take(value);
                }
            }
            "project_trust" if matches!(answer["trusted"].as_str(), Some("yes" | "no")) => {
                self.answer = answer;
                return true;
            }
            "mcp_elicitation" | "mcp_elicitation_result"
                if matches!(answer["action"].as_str(), Some("accept" | "decline" | "cancel")) =>
            {
                if kind == "mcp_elicitation_result" {
                    event["action"] = json!(answer["action"]);
                    if let Some(content) = answer.get("content") {
                        event["content"] = json!(content);
                    } else if let Some(event) = event.as_object_mut() {
                        event.remove("content");
                    }
                }
                if self.answer.is_null() || kind == "mcp_elicitation_result" || answer["action"] == "decline" {
                    self.answer = answer;
                }
                return kind == "mcp_elicitation" && self.answer["action"] == "decline";
            }
            "prompt_expansion" => {
                if answer["action"] == "block" {
                    self.answer = answer;
                    return true;
                }
                if answer["action"] == "context"
                    && let Some(text) = answer["text"].as_str()
                {
                    self.text.push(text.into());
                }
            }
            "user_bash" => {
                self.answer = answer;
                return true;
            }
            _ => {}
        }
        false
    }

    fn resources(&mut self, path: &str, answer: &mut Value) {
        for key in ["skillPaths", "promptPaths", "themePaths", "contextEntries"] {
            let mut values = self
                .resources
                .remove(key)
                .and_then(|value| if let Value::Array(value) = value { Some(value) } else { None })
                .unwrap_or_default();
            for resource in answer[key].as_array_mut().into_iter().flatten() {
                if key == "contextEntries" && resource.is_object() {
                    resource["extensionPath"] = json!(path);
                    values.push(std::mem::take(resource));
                } else if resource.is_string() {
                    values.push(json!({"path":resource,"extensionPath":path}));
                }
            }
            self.resources.insert(key.into(), Value::Array(values));
        }
    }

    fn finish(self, kind: &str, mut event: Value) -> Value {
        match kind {
            "tool_call" => {
                let mut answer = if self.answer.is_object() { self.answer } else { json!({"block":false}) };
                answer["input"] = std::mem::take(&mut event["input"]);
                answer
            }
            "tool_result" if self.changed => {
                select(&event, &["content", "details", "structuredContent", "isError", "usage"])
            }
            "message_end" if self.changed => std::mem::take(&mut event["message"]),
            "message_display" if self.changed => std::mem::take(&mut event["text"]),
            "before_provider_headers" => std::mem::take(&mut event["headers"]),
            "before_provider_request" => std::mem::take(&mut event["payload"]),
            "before_agent_start" => {
                json!({"messages":self.messages,"systemPromptOptions":event["systemPromptOptions"]})
            }
            "input" if self.answer.is_null() && self.changed => {
                json!({"action":"transform","text":event["text"],"images":event["images"]})
            }
            "input" if self.answer.is_null() => json!({"action":"continue"}),
            "resources_discover" => Value::Object(self.resources),
            "cache_warming_decision" => std::mem::take(&mut event["action"]),
            "project_trust" => json!({"result":self.answer,"errors":self.errors}),
            "prompt_expansion" if self.answer.is_null() && !self.text.is_empty() => {
                json!({"action":"context","text":self.text.join("\n\n")})
            }
            "prompt_expansion" if self.answer.is_null() => json!({"action":"continue"}),
            _ => self.answer,
        }
    }
}

fn report(runner: &ExtensionRunner, path: String, kind: &str, error: String) {
    runner.emit_error(super::ExtensionError { extension_path: path, event: kind.into(), error, stack: None });
}

async fn emit_context(runner: &ExtensionRunner, mut messages: Value) -> Value {
    for kind in ["context", "context_with_system"] {
        for handler in handlers(runner, kind) {
            let visible = if kind == "context" {
                messages
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|message| message["role"] != "system")
                    .cloned()
                    .collect()
            } else {
                std::mem::take(&mut messages)
            };
            let mut event = json!({"type":kind});
            event["messages"] = visible;
            let result = handler.call(runner, kind, &mut event).await;
            if kind == "context_with_system" {
                messages = std::mem::take(&mut event["messages"]);
            }
            match result {
                Ok(mut value) if value["messages"].is_array() => {
                    if kind == "context" {
                        let head = messages
                            .as_array_mut()
                            .into_iter()
                            .flatten()
                            .rev()
                            .find(|message| message["role"] == "system");
                        if let (Some(head), Some(returned)) = (head, value["messages"].as_array_mut()) {
                            returned.insert(0, std::mem::take(head));
                        }
                    }
                    messages = std::mem::take(&mut value["messages"]);
                }
                Ok(_) => {}
                Err(error) => report(runner, handler.path(), kind, error.message),
            }
        }
    }
    messages
}

fn start_watchers(runner: &ExtensionRunner) {
    if runner.mode() != ExtensionMode::Tui {
        return;
    }
    for plugin in runner.native_host.plugins() {
        let weak_runner = runner.weak();
        let weak_plugin = Arc::downgrade(&plugin);
        let token = plugin.lifetime.clone();
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_millis(250));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last = [Value::Null, Value::Null];
            loop {
                tokio::select! { () = token.cancelled() => return, _ = timer.tick() => {} }
                let (Some(runner), Some(plugin)) = (weak_runner.upgrade(), weak_plugin.upgrade()) else { return };
                if !plugin.active.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                for (index, kind) in ["footer", "theme"].into_iter().enumerate() {
                    if !lock(&plugin.registrations).events.contains(&format!("{kind}_changed")) {
                        continue;
                    }
                    let payload = if kind == "footer" {
                        methods::footer(&runner)
                    } else {
                        crate::extensions::ops_host::theme_snapshot(&crate::theme::theme())
                    };
                    if !last[index].is_null() && payload != last[index] {
                        plugin.notify(&format!("{kind}.changed"), json!({(kind):payload}));
                    }
                    last[index] = payload;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_merge_patch_replaces_arrays_and_removes_fields() {
        let mut event = json!({"input":{"path":"old","keep":true},"details":[1,2]});
        let patch = json!({"input":{"path":null,"other":"new"},"details":[3]});
        let Value::Object(patch) = patch else { unreachable!() };
        merge_objects(&mut event, patch);
        assert_eq!(event, json!({"input":{"keep":true,"other":"new"},"details":[3]}));
    }

    #[test]
    fn tool_and_session_hooks_follow_compatibility_precedence() {
        let mut state = Results::default();
        let mut event = json!({"input":{"name":"after"}});
        assert!(state.apply("tool_call", "a", &mut event, json!({"block":true,"reason":"denied"})));
        assert_eq!(
            state.finish("tool_call", event),
            json!({"block":true,"extensionPath":"a","input":{"name":"after"},"reason":"denied"})
        );
        let mut state = Results::default();
        let mut event = json!({});
        assert!(!state.apply("session_before_compact", "a", &mut event, json!({"compaction":{"summary":"x"}})));
        assert!(!state.apply("session_before_compact", "b", &mut event, json!({"customInstructions":"more"})));
        assert_eq!(
            state.finish("session_before_compact", event),
            json!({"compaction":{"summary":"x"},"customInstructions":"more"})
        );
    }
}
