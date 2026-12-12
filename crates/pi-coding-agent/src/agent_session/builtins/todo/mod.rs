//! Native Todo uses the marketplace extension's `rpiv-todo-state` snapshots on the active branch.

mod actions;
mod format;
mod guidance;
mod params;
mod phases;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use pi_agent::{AgentTool, AgentToolResult, ToolUpdateCallback};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::{AgentSession, AgentSessionEvent, lock};
use crate::session::SessionManager;

const NAME: &str = "todo";
const STATE_ENTRY: &str = "rpiv-todo-state";

/// Status of a task in the session's Todo list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Deleted => "deleted",
        }
    }

    fn can_become(self, next: Self) -> bool {
        use TodoStatus::*;
        self == next
            || matches!(
                (self, next),
                (Pending, InProgress | Completed | Deleted)
                    | (InProgress, Pending | Completed | Deleted)
                    | (Completed, Deleted)
            )
    }
}

/// Task in display order. `text` is stored as `subject` in the session format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub id: u64,
    #[serde(rename = "subject")]
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PhaseStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

impl PhaseStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Phase {
    id: u64,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    status: PhaseStatus,
}

const fn first_id() -> u64 {
    1
}

fn is_first_id(id: &u64) -> bool {
    *id == first_id()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TodoState {
    tasks: Vec<TodoItem>,
    next_id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    phases: Vec<Phase>,
    #[serde(default = "first_id", skip_serializing_if = "is_first_id")]
    next_phase_id: u64,
}

impl Default for TodoState {
    fn default() -> Self {
        Self { tasks: Vec::new(), next_id: first_id(), phases: Vec::new(), next_phase_id: first_id() }
    }
}

impl TodoState {
    fn phase(&self, id: u64) -> Option<&Phase> {
        self.phases.iter().find(|phase| phase.id == id)
    }

    fn visible_items(&self) -> impl Iterator<Item = &TodoItem> {
        self.tasks.iter().filter(|item| item.status != TodoStatus::Deleted)
    }

    fn replay(manager: &SessionManager) -> Self {
        let mut last_result = None;
        let branch =
            std::iter::successors(manager.leaf_entry(), |entry| entry.parent_id().and_then(|id| manager.get_entry(id)));
        for entry in branch.take(manager.entry_count()) {
            let raw = entry.raw();
            match raw.get("type").and_then(Value::as_str) {
                Some("custom") if raw.get("customType").and_then(Value::as_str) == Some(STATE_ENTRY) => {
                    if let Some(state) = raw.get("data").and_then(|data| Self::deserialize(data).ok()) {
                        return state;
                    }
                }
                Some("message") if last_result.is_none() => {
                    if let Some(message) = raw.get("message")
                        && message["role"] == "toolResult"
                        && message["toolName"] == NAME
                    {
                        last_result = Self::deserialize(&message["details"]).ok();
                    }
                }
                _ => {}
            }
        }
        last_result.unwrap_or_default()
    }
}

#[derive(Serialize)]
struct Details<'a> {
    action: &'static str,
    params: Value,
    #[serde(flatten)]
    state: &'a TodoState,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

#[derive(Clone, PartialEq, Eq)]
struct TodoCacheKey {
    session_id: String,
    leaf_id: Option<String>,
    entry_count: usize,
}

impl TodoCacheKey {
    fn from_manager(manager: &SessionManager) -> Self {
        Self {
            session_id: manager.session_id().to_string(),
            leaf_id: manager.leaf_id().map(str::to_owned),
            entry_count: manager.entry_count(),
        }
    }
}

struct TodoCache {
    key: TodoCacheKey,
    state: TodoState,
}

pub(crate) struct TodoTool {
    session: Weak<AgentSession>,
    guidance: guidance::Guidance,
    cache: Mutex<Option<TodoCache>>,
}

impl TodoTool {
    pub(super) fn load(session: &AgentSession, previous: Option<Arc<Self>>) -> Arc<Self> {
        let guidance = guidance::Guidance::load(session);
        previous
            .filter(|tool| tool.guidance == guidance)
            .unwrap_or_else(|| Arc::new(Self { session: session.weak.clone(), guidance, cache: Mutex::default() }))
    }

    fn cached_state(&self, manager: &SessionManager) -> TodoState {
        let key = TodoCacheKey::from_manager(manager);
        if let Some(cached) = lock(&self.cache).as_ref()
            && cached.key == key
        {
            return cached.state.clone();
        }
        let state = TodoState::replay(manager);
        *lock(&self.cache) = Some(TodoCache { key, state: state.clone() });
        state
    }
}

#[async_trait]
impl AgentTool for TodoTool {
    fn name(&self) -> &str {
        NAME
    }

    fn label(&self) -> &str {
        "Todo"
    }

    fn description(&self) -> &str {
        "Track tasks and phases for complex work with 3+ steps or a user-provided task list."
    }

    fn parameters(&self) -> Value {
        params::schema()
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some(&self.guidance.snippet)
    }

    fn prompt_guidelines(&self) -> Vec<String> {
        self.guidance.guidelines.clone()
    }

    fn prepare_arguments(&self, args: Value) -> anyhow::Result<Value> {
        Ok(params::prepare(args))
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        cancel: CancellationToken,
        _on_update: ToolUpdateCallback,
    ) -> anyhow::Result<AgentToolResult> {
        let session = self.session.upgrade().ok_or_else(|| anyhow::anyhow!("The Todo session has closed"))?;
        let (result, entry) = {
            let mut manager = session.session_manager();
            anyhow::ensure!(!cancel.is_cancelled(), "Todo call was cancelled");
            let (result, entry, state) = execute(&mut manager, params::prepare(args))?;
            *lock(&self.cache) = Some(TodoCache { key: TodoCacheKey::from_manager(&manager), state });
            (result, entry)
        };
        if let Some(entry) = entry {
            session.emit(&AgentSessionEvent::EntryAppended { entry });
        }
        Ok(result)
    }
}

fn execute(manager: &mut SessionManager, args: Value) -> anyhow::Result<(AgentToolResult, Option<Value>, TodoState)> {
    let mut state = TodoState::replay(manager);
    let mut action = params::Action::List;
    let outcome = params::Action::parse(&args).and_then(|parsed| {
        let input = params::parse(&args)?;
        action = parsed;
        state.apply(action, input)
    });
    let details = serde_json::to_value(Details {
        action: action.details_name(),
        params: args,
        state: &state,
        error: outcome.as_ref().err().map(String::as_str),
    })?;
    let entry = if matches!(outcome, Ok(actions::Change::Write(_))) {
        let id = manager.append_custom_entry(STATE_ENTRY, Some(details.clone()))?;
        manager.get_entry(&id).map(|entry| Value::Object(entry.raw().clone()))
    } else {
        None
    };
    let text = match outcome {
        Ok(actions::Change::Read(text) | actions::Change::Write(text)) => text,
        Err(message) => format!("Error: {message}"),
    };
    Ok((AgentToolResult::text(text).with_details(details), entry, state))
}

impl AgentSession {
    fn todo_state(&self) -> TodoState {
        let tool = lock(&self.builtins).todo.clone();
        let manager = self.session_manager();
        match tool {
            Some(tool) => tool.cached_state(&manager),
            None => TodoState::replay(&manager),
        }
    }

    /// Returns the current branch's visible Todo items, ordered as stored by the tool.
    pub fn todo_snapshot(&self) -> Vec<TodoItem> {
        let mut state = self.todo_state();
        state.tasks.retain(|item| item.status != TodoStatus::Deleted);
        state.tasks
    }

    /// Returns the grouped text listing for `/todos`.
    pub fn todo_list_text(&self) -> String {
        format::grouped(&self.todo_state())
    }
}
