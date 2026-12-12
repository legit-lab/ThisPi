//! The four Antigravity Swarm tools: `swarm`, `post_message`, `read_board`, and `swarm_wait`.

use std::sync::Arc;

use async_trait::async_trait;
use pi_agent::{AgentTool, AgentToolResult, ToolUpdateCallback};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::super::super::lock;
use super::board::{WakeMode, utc_timestamp_now};
use super::channels::{MAIN, is_narrator_name};
use super::narrator::SwarmOverview;
use super::prompts::{
    POST_MESSAGE_DESCRIPTION, READ_BOARD_DESCRIPTION, SWARM_TOOL_DESCRIPTION, SWARM_WAIT_DESCRIPTION,
    UPDATE_OVERVIEW_DESCRIPTION, post_message_schema, read_board_schema, swarm_tool_schema, swarm_wait_schema,
    update_overview_schema,
};
use super::runtime::{AddWorkerRequest, ModelScope, SwarmRuntime};
use super::workspace::WorkspaceMode;

pub(crate) struct SwarmTool {
    runtime: Arc<SwarmRuntime>,
    caller: String,
}

impl SwarmTool {
    pub fn for_coordinator(runtime: Arc<SwarmRuntime>) -> Self {
        Self { runtime, caller: "coordinator".to_string() }
    }

    pub fn for_member(runtime: Arc<SwarmRuntime>, caller: &str) -> Self {
        Self { runtime, caller: caller.to_string() }
    }

    pub fn runtime(&self) -> &Arc<SwarmRuntime> {
        &self.runtime
    }
}

#[derive(Deserialize)]
struct SwarmArgs {
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    brief: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    fork: Option<String>,
    #[serde(default)]
    n: Option<usize>,
    #[serde(default)]
    tasks: Vec<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    all: bool,
    #[serde(default)]
    channels: Option<Vec<String>>,
    #[serde(default)]
    op: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    topic: Option<String>,
}

#[async_trait]
impl AgentTool for SwarmTool {
    fn name(&self) -> &str {
        "swarm"
    }

    fn label(&self) -> &str {
        "Swarm"
    }

    fn description(&self) -> &str {
        SWARM_TOOL_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        swarm_tool_schema()
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some(
            "Manage an active swarm on the shared message board (ONLY when the user invoked `/swarm` or asked for a swarm)",
        )
    }

    fn prompt_guidelines(&self) -> Vec<String> {
        if self.caller == "coordinator" {
            vec![
                "ONLY call `swarm` when the user explicitly invoked `/swarm`, explicitly asked for a swarm, or this conversation already has an active swarm. NEVER start or inspect a swarm on your own.".into(),
            ]
        } else {
            Vec::new()
        }
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        if cancel.is_cancelled() {
            return Ok(AgentToolResult::error("Cancelled"));
        }
        if !self.runtime.accepts_calls() {
            return Ok(AgentToolResult::error("Start Swarm explicitly with /swarm <task>."));
        }
        let parsed: SwarmArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(AgentToolResult::error(format!("Invalid swarm arguments: {err}"))),
        };
        match parsed.action.as_str() {
            "status" => {
                let text = lock(&self.runtime.board).status_text();
                let snap = self.runtime.snapshot();
                Ok(AgentToolResult::text(text).with_details(json!({
                    "action": "status",
                    "active": snap.active,
                    "title": snap.title,
                    "head": snap.head,
                    "members": snap.members.len(),
                })))
            }
            "models" => {
                let scope = if parsed.all { ModelScope::All } else { ModelScope::Suggested };
                match self.runtime.list_models(scope) {
                    Ok(models) => {
                        let lines: Vec<String> = models
                            .iter()
                            .map(|m| {
                                let cur = if m.current { " (current)" } else { "" };
                                if m.exhausted {
                                    let resets = m.quota_resets.as_deref().unwrap_or("soon");
                                    let note = m.quota_note.as_deref().unwrap_or("quota exhausted");
                                    format!(
                                        "{}{cur} — quota_remaining={} resets={} ({note})",
                                        m.id, m.quota_remaining, resets
                                    )
                                } else {
                                    format!("{}{cur} — quota_remaining={}", m.id, m.quota_remaining)
                                }
                            })
                            .collect();
                        Ok(AgentToolResult::text(format!("Available models:\n{}", lines.join("\n")))
                            .with_details(json!({ "action": "models", "models": models })))
                    }
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            "title" => {
                let title = parsed.title.as_deref().unwrap_or("");
                match self.runtime.set_title(&self.caller, title) {
                    Ok(set) => Ok(AgentToolResult::text(format!("Swarm title set to \"{set}\"."))
                        .with_details(json!({ "action": "title", "title": set }))),
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            "add" => {
                let Some(name) = parsed.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Ok(AgentToolResult::error("`name` is required for action:\"add\"."));
                };
                let Some(brief) = parsed.brief.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Ok(AgentToolResult::error("`brief` is required for action:\"add\"."));
                };
                let workspace = match WorkspaceMode::parse(parsed.workspace.as_deref()) {
                    Ok(ws) => ws,
                    Err(err) => return Ok(AgentToolResult::error(err)),
                };
                let req = AddWorkerRequest {
                    caller: self.caller.clone(),
                    name: name.to_string(),
                    brief: brief.to_string(),
                    model: parsed.model,
                    workspace,
                    fork: parsed.fork,
                    n: parsed.n,
                    tasks: parsed.tasks,
                    channels: parsed.channels,
                };
                match self.runtime.add_workers(req, &cancel).await {
                    Ok(res) => {
                        let lines: Vec<String> = res
                            .spawned
                            .iter()
                            .map(|w| {
                                let ch = if w.channel == MAIN { String::new() } else { format!(" in #{}", w.channel) };
                                format!(
                                    "Added worker `@{}` (brief #{}{}, model {}, workspace {})",
                                    w.name, w.seq, ch, w.model, w.workspace
                                )
                            })
                            .collect();
                        let details = json!({
                            "action": "add",
                            "spawned": res.spawned.iter().map(|w| json!({
                                "name": w.name,
                                "seq": w.seq,
                                "channel": w.channel,
                                "model": w.model,
                                "workspace": w.workspace,
                            })).collect::<Vec<_>>(),
                        });
                        Ok(AgentToolResult::text(lines.join("\n")).with_details(details))
                    }
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            "kill" => {
                let Some(name) = parsed.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Ok(AgentToolResult::error("`name` is required for action:\"kill\"."));
                };
                match self.runtime.kill_member(&self.caller, name) {
                    Ok(killed) => Ok(AgentToolResult::text(format!("Killed: {}.", killed.join(", ")))
                        .with_details(json!({ "action": "kill", "killed": killed }))),
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            "model" => {
                match self.runtime.switch_model(&self.caller, parsed.name.as_deref(), parsed.model.as_deref()).await {
                    Ok(msg) => Ok(AgentToolResult::text(msg).with_details(json!({ "action": "model" }))),
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            "channel" => {
                let op = parsed.op.as_deref().unwrap_or("list");
                match self.runtime.channel_action(
                    &self.caller,
                    op,
                    parsed.channel.as_deref(),
                    parsed.topic.as_deref(),
                    parsed.name.as_deref(),
                ) {
                    Ok(msg) => Ok(AgentToolResult::text(msg).with_details(json!({ "action": "channel", "op": op }))),
                    Err(err) => Ok(AgentToolResult::error(err)),
                }
            }
            other => Ok(AgentToolResult::error(format!(
                "Unknown swarm action `{other}`. Use status, models, add, model, kill, title, or channel."
            ))),
        }
    }
}

pub(crate) struct PostMessageTool {
    runtime: Arc<SwarmRuntime>,
    caller: String,
}

impl PostMessageTool {
    pub fn new(runtime: Arc<SwarmRuntime>, caller: &str) -> Self {
        Self { runtime, caller: caller.to_string() }
    }
}

#[derive(Deserialize)]
struct PostArgs {
    text: String,
    #[serde(default)]
    channel: Option<String>,
}

#[async_trait]
impl AgentTool for PostMessageTool {
    fn name(&self) -> &str {
        "post_message"
    }

    fn label(&self) -> &str {
        "Post Message"
    }

    fn description(&self) -> &str {
        POST_MESSAGE_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        post_message_schema()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        if cancel.is_cancelled() {
            return Ok(AgentToolResult::error("Cancelled"));
        }
        if !self.runtime.accepts_calls() {
            return Ok(AgentToolResult::error("This Swarm is stopped."));
        }
        if is_narrator_name(&self.caller) {
            return Ok(AgentToolResult::error(
                "The narrator never posts to the board. Use `update_overview` to update view.json instead.",
            ));
        }
        let parsed: PostArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(AgentToolResult::error(format!("Invalid post_message arguments: {err}"))),
        };
        if parsed.text.trim().is_empty() {
            return Ok(AgentToolResult::error("`text` cannot be empty."));
        }
        let result = lock(&self.runtime.board).post(&self.caller, parsed.text, None, parsed.channel, None);
        match result {
            Ok(msg) => {
                self.runtime.notify_ui();
                let ch = msg.channel_name();
                Ok(AgentToolResult::text(format!("Posted #{} in #{ch} as @{}.", msg.seq, msg.agent))
                    .with_details(json!({ "seq": msg.seq, "channel": ch, "agent": msg.agent })))
            }
            Err(err) => Ok(AgentToolResult::error(err)),
        }
    }
}

pub(crate) struct ReadBoardTool {
    runtime: Arc<SwarmRuntime>,
    caller: String,
}

impl ReadBoardTool {
    pub fn new(runtime: Arc<SwarmRuntime>, caller: &str) -> Self {
        Self { runtime, caller: caller.to_string() }
    }
}

#[derive(Deserialize)]
struct ReadBoardArgs {
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    seqs: Option<Vec<u64>>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    status: bool,
}

#[async_trait]
impl AgentTool for ReadBoardTool {
    fn name(&self) -> &str {
        "read_board"
    }

    fn label(&self) -> &str {
        "Read Board"
    }

    fn description(&self) -> &str {
        READ_BOARD_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        read_board_schema()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        if cancel.is_cancelled() {
            return Ok(AgentToolResult::error("Cancelled"));
        }
        if !self.runtime.accepts_calls() {
            return Ok(AgentToolResult::error("This Swarm is stopped."));
        }
        let parsed: ReadBoardArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(AgentToolResult::error(format!("Invalid read_board arguments: {err}"))),
        };
        if parsed.status {
            let text = lock(&self.runtime.board).status_text();
            return Ok(AgentToolResult::text(text));
        }
        let (messages, head) = {
            let mut board = lock(&self.runtime.board);
            let page =
                board.read(&self.caller, parsed.since, parsed.limit, parsed.seqs.as_deref(), parsed.channel.as_deref());
            if parsed.seqs.is_none()
                && parsed.channel.as_deref().is_none_or(|channel| channel == "*")
                && let Some(message) = page.0.last()
            {
                board.mark_read(&self.caller, message.seq);
            }
            page
        };
        let payload = json!({ "head": head, "messages": messages });
        let formatted = if messages.is_empty() {
            format!("No messages (board head #{head}).")
        } else {
            let mut lines = vec![format!("Board (head #{head}, showing {}):", messages.len())];
            for msg in &messages {
                let ch = if msg.channel_name() == MAIN { String::new() } else { format!(" #{}", msg.channel_name()) };
                lines.push(format!("#{} [{}]{} @{}: {}", msg.seq, msg.time, ch, msg.agent, msg.text));
            }
            lines.join("\n")
        };
        Ok(AgentToolResult::text(formatted).with_details(payload))
    }
}

pub(crate) struct SwarmWaitTool {
    runtime: Arc<SwarmRuntime>,
    caller: String,
}

impl SwarmWaitTool {
    pub fn new(runtime: Arc<SwarmRuntime>, caller: &str) -> Self {
        Self { runtime, caller: caller.to_string() }
    }
}

#[derive(Deserialize)]
struct SwarmWaitArgs {
    since: u64,
    #[serde(default = "default_mentions_only")]
    mentions_only: bool,
}

const fn default_mentions_only() -> bool {
    true
}

#[async_trait]
impl AgentTool for SwarmWaitTool {
    fn name(&self) -> &str {
        "swarm_wait"
    }

    fn label(&self) -> &str {
        "Swarm Wait"
    }

    fn description(&self) -> &str {
        SWARM_WAIT_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        swarm_wait_schema()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        if !self.runtime.accepts_calls() || cancel.is_cancelled() {
            return Ok(AgentToolResult::error("Swarm wait was cancelled or the swarm stopped."));
        }
        let parsed: SwarmWaitArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(AgentToolResult::error(format!("Invalid swarm_wait arguments: {err}"))),
        };
        let wake = if parsed.mentions_only { WakeMode::Mentions } else { WakeMode::Anything };
        match self.runtime.wait_for_messages(&self.caller, parsed.since, wake, cancel).await {
            Ok(text) if self.caller != "coordinator" && text.starts_with("Parked on board") => {
                Ok(AgentToolResult::text(text).with_details(json!({"swarmParked": true})))
            }
            Ok(text) => Ok(AgentToolResult::text(text)),
            Err(err) => Ok(AgentToolResult::error(err)),
        }
    }
}

pub(crate) struct UpdateOverviewTool {
    runtime: Arc<SwarmRuntime>,
    caller: String,
}

impl UpdateOverviewTool {
    pub fn new(runtime: Arc<SwarmRuntime>, caller: &str) -> Self {
        Self { runtime, caller: caller.to_string() }
    }
}

#[derive(Deserialize)]
struct UpdateOverviewArgs {
    #[serde(default = "default_overview_version")]
    version: u32,
    as_of_seq: u64,
    #[serde(default)]
    updated_at: Option<String>,
    headline: String,
    #[serde(default)]
    phase: Option<super::narrator::OverviewPhase>,
    #[serde(default)]
    attention: Vec<super::narrator::OverviewAttention>,
    #[serde(default)]
    workstreams: Vec<super::narrator::OverviewWorkstream>,
    #[serde(default)]
    milestones: Vec<super::narrator::OverviewItem>,
    #[serde(default)]
    risks: Vec<super::narrator::OverviewItem>,
    #[serde(default)]
    feedback_ack: Option<super::narrator::FeedbackAck>,
    #[serde(default)]
    preference: Option<String>,
}

const fn default_overview_version() -> u32 {
    1
}

#[async_trait]
impl AgentTool for UpdateOverviewTool {
    fn name(&self) -> &str {
        "update_overview"
    }

    fn label(&self) -> &str {
        "Update Overview"
    }

    fn description(&self) -> &str {
        UPDATE_OVERVIEW_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        update_overview_schema()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        if cancel.is_cancelled() || !self.runtime.accepts_calls() {
            return Ok(AgentToolResult::error("This Swarm is stopped."));
        }
        if !is_narrator_name(&self.caller) {
            return Ok(AgentToolResult::error("Only the narrator may call `update_overview`."));
        }
        let parsed: UpdateOverviewArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(AgentToolResult::error(format!("Invalid overview payload: {err}"))),
        };
        let view = SwarmOverview {
            version: parsed.version,
            as_of_seq: parsed.as_of_seq,
            updated_at: parsed.updated_at.filter(|s| !s.trim().is_empty()).unwrap_or_else(utc_timestamp_now),
            headline: parsed.headline,
            phase: parsed.phase,
            attention: parsed.attention,
            workstreams: parsed.workstreams,
            milestones: parsed.milestones,
            risks: parsed.risks,
            feedback_ack: parsed.feedback_ack,
        };
        match self.runtime.update_overview(view, parsed.preference.as_deref()) {
            Ok(seq) => Ok(AgentToolResult::text(format!("Updated Swarm Overview (view.json, as_of_seq=#{seq})."))
                .with_details(json!({ "as_of_seq": seq }))),
            Err(err) => Ok(AgentToolResult::error(err)),
        }
    }
}
