//! Swarm coordinator/worker runtime: in-process Rust sessions, reactive board wakeups,
//! fork, model switching, git worktree isolation, and lifecycle cleanup.

mod observers;
mod worker;
mod worker_loop;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use pi_agent::{AgentEvent, SharedTool, combine_usage};
use pi_ai::{Message, Model, StopReason};
use tokio::sync::{Notify, Semaphore, watch};
use tokio_util::sync::CancellationToken;

use super::super::super::hooks::before_tool_call_hook;
use super::super::super::{
    AgentSession, AgentSessionEvent, CreateAgentSessionOptions, PromptDisposition, PromptOptions, StreamingBehavior,
    ToolSource, create_agent_session, lock,
};
use super::board::{
    BoardMessage, BoardState, MAX_PREVIEW_CHARS, MemberEntry, MemberRole, MemberState, SwarmSnapshot, SwarmStepStatus,
    WakeMode, persist_dir_for_session, summarize_tool_call, truncate_chars,
};
use super::channels::{MAIN, copy_prefix, is_monitor_name, is_narrator_name, mentions, validate_worker_name};
use super::monitor::{MonitorDecision, MonitorEngine, monitor_tick_interval};
use super::narrator::{SwarmOverview, append_pref, load_prefs};
use super::prompts::{narrator_system_prompt, worker_initial_message, worker_system_prompt};
use super::quota::{ModelQuotaView, QuotaTracker, classify_quota_error};
use super::tools::{PostMessageTool, ReadBoardTool, SwarmTool, SwarmWaitTool, UpdateOverviewTool};
use super::workspace::{PreparedWorkspace, WorkspaceMode};
use crate::session::{NewSessionOptions, SessionManager, usage::entry_usage};
use crate::tools::ALL_TOOLS;

const MAX_ACTIVE_WORKERS: usize = 8;
const MAX_BATCH_ADD: usize = 8;
const WORKER_TURN_TIMEOUT: Duration = Duration::from_secs(600);
const ABORT_GRACE: Duration = Duration::from_secs(2);
const COORDINATOR_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
const IDLE_GRACE: Duration = Duration::from_millis(250);

struct WorkerHandle {
    session: Arc<AgentSession>,
    cancel: CancellationToken,
    wake: Arc<Notify>,
    wake_override: Arc<Mutex<Option<String>>>,
    workspace: PreparedWorkspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelScope {
    Suggested,
    All,
}

pub struct AddWorkerRequest {
    pub caller: String,
    pub name: String,
    pub brief: String,
    pub model: Option<String>,
    pub workspace: WorkspaceMode,
    pub fork: Option<String>,
    pub n: Option<usize>,
    pub tasks: Vec<String>,
    pub channels: Option<Vec<String>>,
}

pub struct AddWorkerResult {
    pub spawned: Vec<SpawnedWorker>,
}

pub struct SpawnedWorker {
    pub name: String,
    pub seq: u64,
    pub channel: String,
    pub model: String,
    pub workspace: String,
}

pub(crate) struct SwarmRuntime {
    coordinator: Weak<AgentSession>,
    pub(super) board: Mutex<BoardState>,
    pub(super) quota: Mutex<QuotaTracker>,
    board_changed: watch::Sender<()>,
    additions: tokio::sync::Mutex<()>,
    workers: Mutex<BTreeMap<String, WorkerHandle>>,
    monitor_cancel: Mutex<Option<CancellationToken>>,
    slots: Semaphore,
    coordinator_in_wait: AtomicBool,
    watcher_started: AtomicBool,
    board_tools_installed: AtomicBool,
    disposed: AtomicBool,
}

enum WorkerHistory<'a> {
    Fresh,
    Fork(&'a [Message]),
    Resume(Box<SessionManager>),
}

impl SwarmRuntime {
    pub fn new(coordinator: &AgentSession) -> Arc<Self> {
        let (persist_dir, cwd) = {
            let mgr = coordinator.session_manager();
            let dir = mgr.is_persisted().then(|| mgr.session_dir());
            (persist_dir_for_session(dir, mgr.session_id()), coordinator.cwd().to_path_buf())
        };
        let model_label = coordinator.model().as_ref().map(format_model_id).unwrap_or_else(|| "none".to_string());
        Arc::new(Self {
            coordinator: Weak::clone(&coordinator.weak),
            board: Mutex::new(BoardState::new(persist_dir, model_label, cwd)),
            quota: Mutex::new(QuotaTracker::default()),
            board_changed: watch::channel(()).0,
            additions: tokio::sync::Mutex::new(()),
            workers: Mutex::new(BTreeMap::new()),
            monitor_cancel: Mutex::new(None),
            slots: Semaphore::new(MAX_ACTIVE_WORKERS),
            coordinator_in_wait: AtomicBool::new(false),
            watcher_started: AtomicBool::new(false),
            board_tools_installed: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
        })
    }

    pub fn coordinator(&self) -> Option<Arc<AgentSession>> {
        self.coordinator.upgrade()
    }

    pub fn accepts_calls(&self) -> bool {
        self.board_tools_installed.load(Ordering::Acquire) && !self.disposed.load(Ordering::Acquire)
    }

    pub fn mark_active(self: &Arc<Self>) {
        {
            let mut board = lock(&self.board);
            if let Some(coord) = self.coordinator()
                && let Some(model) = coord.model()
                && let Some(entry) = board.members.get_mut("coordinator")
            {
                entry.model = format_model_id(&model);
            }
            board.active = true;
            board.persist_members();
        }
        self.ensure_coordinator_board_tools();
        self.ensure_coordinator_watcher();
    }

    /// Install `post_message`, `read_board`, and `swarm_wait` on the coordinator once swarm activates.
    pub fn ensure_coordinator_board_tools(self: &Arc<Self>) {
        if self.board_tools_installed.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(coordinator) = self.coordinator() else {
            self.board_tools_installed.store(false, Ordering::Release);
            return;
        };
        let tools: Vec<SharedTool> = vec![
            Arc::new(SwarmTool::for_coordinator(Arc::clone(self))),
            Arc::new(PostMessageTool::new(Arc::clone(self), "coordinator")),
            Arc::new(ReadBoardTool::new(Arc::clone(self), "coordinator")),
            Arc::new(SwarmWaitTool::new(Arc::clone(self), "coordinator")),
        ];
        coordinator.register_tools(tools, ToolSource::builtin("swarm"));
    }

    fn ensure_coordinator_watcher(self: &Arc<Self>) {
        if self.watcher_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(coordinator) = self.coordinator() else { return };
        let mut idle = coordinator.idle.subscribe();
        let runtime = Arc::downgrade(self);
        let mut changes = self.board_changed.subscribe();
        tokio::spawn(async move {
            let mut last_nudged = 0;
            loop {
                let changed = tokio::select! {
                    change = changes.changed() => change,
                    change = idle.changed() => change,
                };
                if changed.is_err() {
                    break;
                }
                let Some(rt) = runtime.upgrade() else { break };
                if rt.disposed.load(Ordering::Acquire) {
                    break;
                }
                let Some(coord) = rt.coordinator() else { break };
                if !rt.accepts_calls() {
                    continue;
                }
                rt.resume_addressed_workers(&coord).await;
                if !coord.is_idle() || rt.coordinator_in_wait.load(Ordering::Acquire) {
                    continue;
                }
                let pending = {
                    let board = lock(&rt.board);
                    let Some(entry) = board.members.get("coordinator") else { continue };
                    let since = entry.last_read_seq.max(entry.wait_since).max(last_nudged);
                    board.pending_wake_messages("coordinator", since, entry.wake_mode)
                };
                let Some(latest) = pending.last() else { continue };
                last_nudged = latest.seq;
                let notice = format!(
                    "Swarm board has a message from @{} at #{}. Use read_board with since {} to continue.",
                    latest.agent,
                    latest.seq,
                    pending[0].seq.saturating_sub(1),
                );
                drop(rt);
                let opts = PromptOptions {
                    expand_prompt_templates: false,
                    streaming_behavior: Some(StreamingBehavior::FollowUp),
                    source: Some("extension".into()),
                    abort_epoch: Some(coord.abort_epoch()),
                    ..PromptOptions::default()
                };
                if let Err(error) = coord.prompt_with(&notice, opts).await {
                    coord.notify(
                        &format!("Swarm coordinator wake failed: {error:#}"),
                        super::super::NotifyLevel::Warning,
                    );
                }
            }
        });
    }

    pub fn snapshot(&self) -> SwarmSnapshot {
        let warnings = lock(&self.quota).warnings(SystemTime::now());
        lock(&self.board).snapshot(warnings)
    }

    pub fn notify_ui(&self) {
        self.board_changed.send_replace(());
        if let Some(coord) = self.coordinator() {
            coord.emit(&AgentSessionEvent::QueueUpdate {
                steering: coord.steering_messages(),
                follow_up: coord.follow_up_messages(),
            });
        }
    }

    pub fn set_title(&self, caller: &str, title: &str) -> Result<String, String> {
        if caller != "coordinator" {
            return Err("Only the coordinator may set the swarm title.".into());
        }
        let cleaned = title.trim();
        if cleaned.is_empty() {
            return Err("Swarm title cannot be empty.".into());
        }
        let mut board = lock(&self.board);
        board.active = true;
        board.title = Some(cleaned.to_string());
        board.persist_members();
        drop(board);
        self.notify_ui();
        Ok(cleaned.to_string())
    }

    pub fn list_models(&self, scope: ModelScope) -> Result<Vec<ModelQuotaView>, String> {
        let coord = self.coordinator().ok_or_else(|| "Swarm session is closed.".to_string())?;
        let runtime = coord.model_runtime();
        let show_all = scope == ModelScope::All;
        let cap = if show_all { 200 } else { 30 };
        let current = coord.model().as_ref().map(format_model_id);
        let now = SystemTime::now();
        let mut quota = lock(&self.quota);
        quota.prune_expired(now);

        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        let available = runtime.available_models();
        let extra = if show_all { runtime.all_models() } else { Vec::new() };
        for model in available.into_iter().chain(extra) {
            if out.len() >= cap {
                break;
            }
            let id = format_model_id(&model);
            if seen.insert(id.clone()) {
                out.push(quota.model_view(&id, current.as_deref(), now));
            }
        }
        if out.is_empty()
            && let Some(cur) = current
        {
            out.push(quota.model_view(&cur, Some(cur.as_str()), now));
        }
        Ok(out)
    }

    pub fn resolve_model(&self, caller: &str, requested: Option<&str>) -> Result<Model, String> {
        let coord = self.coordinator().ok_or_else(|| "Swarm session is closed.".to_string())?;
        let caller_session = self.session_for_member(caller).unwrap_or_else(|| Arc::clone(&coord));
        let Some(query) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            return caller_session
                .model()
                .or_else(|| coord.model())
                .ok_or_else(|| "No active model selected in this session.".to_string());
        };
        if let Some((provider, id)) = query.split_once('/')
            && let Some(model) = coord.model_runtime().get_model(provider, id)
        {
            return Ok(model);
        }
        if let Some(model) = coord
            .model_runtime()
            .all_models()
            .into_iter()
            .find(|m| m.id.eq_ignore_ascii_case(query) || m.name.eq_ignore_ascii_case(query))
        {
            return Ok(model);
        }
        Err(format!("Model `{query}` was not found. Call swarm(action:\"models\") to see available models."))
    }

    fn session_for_member(&self, name: &str) -> Option<Arc<AgentSession>> {
        if name == "coordinator" {
            return self.coordinator();
        }
        lock(&self.workers).get(name).map(|h| Arc::clone(&h.session))
    }

    fn caller_cwd(&self, caller: &str) -> Option<PathBuf> {
        self.session_for_member(caller).map(|s| s.cwd().to_path_buf())
    }

    pub fn kill_member(&self, caller: &str, name: &str) -> Result<Vec<String>, String> {
        let targets: Vec<String> = {
            let board = lock(&self.board);
            if let Some(entry) = board.members.get(name) {
                if entry.is_coordinator() {
                    return Err("Cannot kill the coordinator.".into());
                }
                if entry.state == MemberState::Killed {
                    return Err(format!("Worker `{name}` is already killed."));
                }
                vec![name.to_string()]
            } else {
                // Group kill: `<name>-1`..`<name>-<k>`
                let group: Vec<String> = board
                    .members
                    .values()
                    .filter(|m| m.state.is_live() && copy_prefix(&m.name) == Some(name))
                    .map(|m| m.name.clone())
                    .collect();
                if group.is_empty() {
                    return Err(format!("No live worker or group named `{name}`."));
                }
                group
            }
        };

        // Permission check: workers may kill only helpers they added.
        if caller != "coordinator" {
            let board = lock(&self.board);
            for target in &targets {
                let allowed =
                    board.members.get(target).and_then(|m| m.added_by.as_deref()).is_some_and(|adder| adder == caller);
                if !allowed {
                    return Err(format!(
                        "Permission denied: `{caller}` may kill only helpers it added (ask @coordinator to kill `{target}`)."
                    ));
                }
            }
        }

        for target in &targets {
            if is_monitor_name(target)
                && let Some(cancel) = lock(&self.monitor_cancel).take()
            {
                cancel.cancel();
            }
            if let Some(handle) = lock(&self.workers).remove(target) {
                handle.cancel.cancel();
                let owner = Weak::clone(&self.coordinator);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(async move {
                        handle.session.wait_for_idle().await;
                        handle.session.dispose();
                        let cleanup = tokio::task::spawn_blocking(move || handle.workspace.cleanup()).await;
                        if let Some(owner) = owner.upgrade() {
                            let message = match cleanup {
                                Ok(Ok(())) => return,
                                Ok(Err(error)) => error,
                                Err(error) => error.to_string(),
                            };
                            owner.notify(&message, super::super::NotifyLevel::Warning);
                        }
                    });
                }
            }
            let mut board = lock(&self.board);
            if let Some(entry) = board.members.get_mut(target) {
                entry.state = MemberState::Killed;
                entry.current_action = None;
                entry.finished_ms = Some(entry.started.elapsed().as_millis() as u64);
            }
            board.persist_members();
        }
        self.notify_ui();
        Ok(targets)
    }

    pub async fn switch_model(
        &self,
        caller: &str,
        target: Option<&str>,
        requested_model: Option<&str>,
    ) -> Result<String, String> {
        let target_name = target.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(caller);
        let new_model = self.resolve_model(caller, requested_model)?;
        self.check_model_quota(&new_model)?;
        let label = format_model_id(&new_model);

        if target_name == "coordinator" {
            if caller != "coordinator" {
                return Err("Only the coordinator may switch its own model.".into());
            }
            let coord = self.coordinator().ok_or_else(|| "Swarm session is closed.".to_string())?;
            coord.set_model(new_model, true).await.map_err(|e| format!("Failed to switch coordinator model: {e:#}"))?;
            let mut board = lock(&self.board);
            if let Some(entry) = board.members.get_mut("coordinator") {
                entry.model = label.clone();
            }
            board.persist_members();
            drop(board);
            self.notify_ui();
            return Ok(format!("Switched coordinator model to {label}."));
        }

        if caller != "coordinator" && target_name != caller {
            let board = lock(&self.board);
            let allowed =
                board.members.get(target_name).and_then(|m| m.added_by.as_deref()).is_some_and(|adder| adder == caller);
            if !allowed {
                return Err(format!("Permission denied: `{caller}` may switch only itself or helpers it added."));
            }
        }

        {
            let board = lock(&self.board);
            let entry = board.members.get(target_name).ok_or_else(|| format!("Unknown worker `{target_name}`."))?;
            if entry.state == MemberState::Killed {
                return Err(format!("Worker `{target_name}` is killed; use `add` for a fresh worker."));
            }
            if target_name != caller && entry.state == MemberState::Working {
                return Err(format!("Worker `{target_name}` is currently working; wait for it to stop first."));
            }
        }

        if is_monitor_name(target_name) {
            let mut board = lock(&self.board);
            if let Some(entry) = board.members.get_mut(target_name) {
                entry.model = label.clone();
                entry.error = None;
            }
            board.persist_members();
            drop(board);
            self.notify_ui();
            return Ok(format!("Updated monitor `{target_name}` model label to {label} (stall checks run locally)."));
        }

        let (session, wake, wake_override) = {
            let workers = lock(&self.workers);
            let handle = workers.get(target_name).ok_or_else(|| format!("Worker `{target_name}` is not loaded."))?;
            (Arc::clone(&handle.session), Arc::clone(&handle.wake), Arc::clone(&handle.wake_override))
        };
        session.set_model(new_model, true).await.map_err(|e| format!("Failed to switch model: {e:#}"))?;
        {
            let mut board = lock(&self.board);
            if let Some(entry) = board.members.get_mut(target_name) {
                entry.model = label.clone();
                entry.error = None;
            }
            board.persist_members();
        }
        if target_name != caller {
            *lock(&wake_override) = Some(format!(
                "[swarm] Your model was switched to {label}. Resume any unfinished work, or call swarm_wait if idle."
            ));
            wake.notify_one();
        }
        self.notify_ui();
        Ok(format!("Switched `{target_name}` to model {label}."))
    }

    pub fn channel_action(
        &self,
        caller: &str,
        op: &str,
        channel: Option<&str>,
        topic: Option<&str>,
        target: Option<&str>,
    ) -> Result<String, String> {
        let mut board = lock(&self.board);
        match op {
            "list" => {
                if board.channels.is_empty() {
                    return Ok("Channels: #main (default). No custom channels created.".into());
                }
                let mut lines = vec!["Channels:".to_string()];
                for ch in board.channels.values() {
                    let subs = board
                        .members
                        .values()
                        .filter(|m| {
                            m.state.is_live()
                                && !m.is_coordinator()
                                && m.channels.as_deref().is_some_and(|list| list.iter().any(|c| c == &ch.name))
                        })
                        .count();
                    let state = if ch.archived { " [archived]" } else { "" };
                    lines.push(format!(
                        "- #{}{state} ({subs} subscribers, by {}) — {}",
                        ch.name, ch.created_by, ch.topic
                    ));
                }
                Ok(lines.join("\n"))
            }
            "create" => {
                let name = channel.map(str::trim).filter(|s| !s.is_empty()).ok_or("`channel` is required.")?;
                let msg = board.create_channel(caller, name, topic.unwrap_or(""))?;
                drop(board);
                self.notify_ui();
                Ok(format!("Created channel `#{name}` (board #{}).", msg.seq))
            }
            "archive" => {
                let name = channel.map(str::trim).filter(|s| !s.is_empty()).ok_or("`channel` is required.")?;
                let msg = board.archive_channel(caller, name)?;
                drop(board);
                self.notify_ui();
                Ok(format!("Archived channel `#{name}` (board #{}).", msg.seq))
            }
            "subscribe" | "unsubscribe" => {
                let name = channel.map(str::trim).filter(|s| !s.is_empty()).ok_or("`channel` is required.")?;
                let member = target.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(caller);
                if caller != "coordinator" && member != caller {
                    let allowed = board
                        .members
                        .get(member)
                        .and_then(|m| m.added_by.as_deref())
                        .is_some_and(|adder| adder == caller);
                    if !allowed {
                        return Err(format!("Permission denied: `{caller}` may only move itself or its helpers."));
                    }
                }
                let msg = board.update_subscription(caller, member, name, op)?;
                drop(board);
                self.notify_ui();
                Ok(format!("{op}d `{member}` on `#{name}` (board #{}).", msg.seq))
            }
            other => {
                Err(format!("Unknown channel op `{other}`. Use create, list, subscribe, unsubscribe, or archive."))
            }
        }
    }

    pub async fn wait_for_messages(
        &self,
        caller: &str,
        since: u64,
        wake: WakeMode,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let mut changes = self.board_changed.subscribe();
        {
            let mut board = lock(&self.board);
            if let Some(entry) = board.members.get_mut(caller) {
                entry.wake_mode = wake;
                entry.wait_since = since;
            }
            let immediate = board.pending_wake_messages(caller, since, wake);
            if !immediate.is_empty() {
                if let Some(last) = immediate.last()
                    && let Some(entry) = board.members.get_mut(caller)
                    && last.seq > entry.wait_since
                {
                    entry.wait_since = last.seq;
                }
                return Ok(format_wait_wakeup(&immediate, board.head()));
            }
            board.persist_members();
        }

        // On workers, `swarm_wait` records the park cursor and ends the current turn immediately so
        // the worker loop sleeps at zero token cost until a matching message arrives.
        if caller != "coordinator" {
            self.notify_ui();
            return Ok(format!(
                "Parked on board (since #{since}, mode={}). End your turn now without further tool calls; you will wake automatically when a matching message arrives.",
                wake.as_str()
            ));
        }

        // Coordinator actually awaits in-turn so interactive/RPC/print sessions stay continuous.
        self.coordinator_in_wait.store(true, Ordering::Release);
        struct ClearGuard<'a>(&'a AtomicBool);
        impl Drop for ClearGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = ClearGuard(&self.coordinator_in_wait);
        let deadline = tokio::time::Instant::now() + COORDINATOR_WAIT_TIMEOUT;

        loop {
            let (pending, working_workers, head) = {
                let mut board = lock(&self.board);
                let pending = board.pending_wake_messages("coordinator", since, wake);
                let working =
                    board.members.values().filter(|m| !m.is_coordinator() && m.state == MemberState::Working).count();
                let head = board.head();
                if let Some(last) = pending.last()
                    && let Some(entry) = board.members.get_mut("coordinator")
                    && last.seq > entry.wait_since
                {
                    entry.wait_since = last.seq;
                }
                (pending, working, head)
            };
            if !pending.is_empty() {
                return Ok(format_wait_wakeup(&pending, head));
            }
            if working_workers == 0 {
                // Brief grace so a finishing worker's final board post is never missed.
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err("Cancelled".into()),
                    _ = changes.changed() => continue,
                    () = tokio::time::sleep(IDLE_GRACE) => {
                        let board = lock(&self.board);
                        let pending = board.pending_wake_messages("coordinator", since, wake);
                        if !pending.is_empty() {
                            return Ok(format_wait_wakeup(&pending, board.head()));
                        }
                        let still_working = board
                            .members
                            .values()
                            .filter(|m| !m.is_coordinator() && m.state == MemberState::Working)
                            .count();
                        if still_working == 0 {
                            return Ok(format!(
                                "All workers are currently waiting or stopped (head #{}). Call read_board(since: {since}) or swarm(action:\"status\") to decide next steps.",
                                board.head()
                            ));
                        }
                    }
                }
                continue;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err("Cancelled".into()),
                () = tokio::time::sleep_until(deadline) => {
                    return Ok(format!("swarm_wait timed out after {}s (head #{}). Call swarm(action:\"status\").", COORDINATOR_WAIT_TIMEOUT.as_secs(), head));
                }
                _ = changes.changed() => {}
            }
        }
    }

    pub fn stop_all_workers(&self) -> usize {
        self.board_tools_installed.store(false, Ordering::Release);
        if let Some(cancel) = lock(&self.monitor_cancel).take() {
            cancel.cancel();
        }
        let handles = std::mem::take(&mut *lock(&self.workers));
        let count = handles.len();
        for (name, handle) in handles {
            handle.cancel.cancel();
            handle.session.dispose();
            if let Some(entry) = lock(&self.board).members.get_mut(&name)
                && entry.state != MemberState::Killed
            {
                entry.state = MemberState::Stopped;
                entry.current_action = None;
                entry.finished_ms = Some(entry.started.elapsed().as_millis() as u64);
            }
        }
        lock(&self.board).persist_members();
        self.notify_ui();
        count
    }

    pub fn dispose_all(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop_all_workers();
    }
}

fn format_model_id(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

fn format_wait_wakeup(messages: &[BoardMessage], head: u64) -> String {
    let mut lines = vec![format!("Woke on {} new message(s) (board head #{head}):", messages.len())];
    for msg in messages {
        let ch = if msg.channel_name() == MAIN { String::new() } else { format!(" #{}", msg.channel_name()) };
        lines.push(format!("#{}{} @{}: {}", msg.seq, ch, msg.agent, msg.text));
    }
    lines.join("\n")
}
