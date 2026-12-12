//! Shared message board, member roster, channel state, and `board.jsonl` / `members.json` persistence.

mod format;
mod persistence;
mod snapshot;

pub(super) use self::format::utc_timestamp_now;
pub use self::format::{
    format_duration, persist_dir_for_session, single_line_excerpt, summarize_tool_call, truncate_chars,
};
pub use self::snapshot::{SwarmMemberSnapshot, SwarmSnapshot};

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context;
use pi_ai::Usage;
use serde::{Deserialize, Serialize};
use serde_json::json;

use self::persistence::{PersistedRoster, open_optional, read_log};

use super::channels::{
    ChannelControl, ChannelInfo, ChannelView, MAIN, channel_mentions, is_observer_name, mentions_in, sees_in,
    validate_channel_name,
};
use super::narrator::{SwarmOverview, load_view, persist_view, synthesize_overview, validate_overview};
use super::workspace::WorkspaceMode;

const MAX_STEPS: usize = 30;
pub const MAX_PREVIEW_CHARS: usize = 1_600;
const MAX_POST_BYTES: usize = 16 * 1024;
const DEFAULT_READ_LIMIT: usize = 20;
const MAX_READ_MESSAGES: usize = 200;
const MAX_READ_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberRole {
    Coordinator,
    Worker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberState {
    Waiting,
    Working,
    Stopped,
    Killed,
}

impl MemberState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Stopped => "stopped",
            Self::Killed => "killed",
        }
    }

    pub fn is_live(self) -> bool {
        !matches!(self, Self::Killed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WakeMode {
    Mentions,
    Anything,
    Working,
}

impl WakeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mentions => "mentions",
            Self::Anything => "anything",
            Self::Working => "working",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwarmStepStatus {
    Running,
    Ok,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwarmStep {
    pub tool: String,
    pub summary: String,
    pub status: SwarmStepStatus,
    pub duration_ms: Option<u64>,
}

/// One append-only message on the shared board (matches `board.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMessage {
    pub seq: u64,
    pub agent: String,
    pub text: String,
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<ChannelControl>,
}

impl BoardMessage {
    pub fn channel_name(&self) -> &str {
        self.channel.as_deref().filter(|s| !s.is_empty()).unwrap_or(MAIN)
    }

    pub fn is_control(&self) -> bool {
        self.control.is_some()
    }
}

/// Live + historical member state kept inside the board.
pub(super) struct MemberEntry {
    pub name: String,
    pub role: MemberRole,
    pub added_by: Option<String>,
    pub brief: String,
    pub model: String,
    pub workspace_mode: WorkspaceMode,
    pub workspace_path: PathBuf,
    pub state: MemberState,
    pub wake_mode: WakeMode,
    pub wait_since: u64,
    pub last_read_seq: u64,
    pub last_post_seq: u64,
    pub last_post_time: Option<String>,
    pub channels: Option<Vec<String>>,
    pub session_id: Option<String>,
    pub current_action: Option<String>,
    pub steps: Vec<SwarmStep>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub started: Instant,
    pub finished_ms: Option<u64>,
    pub usage: Option<Usage>,
}

impl MemberEntry {
    pub fn is_coordinator(&self) -> bool {
        self.role == MemberRole::Coordinator
    }

    pub fn home_channel(&self) -> &str {
        self.channels.as_deref().and_then(|list| list.first()).map_or(MAIN, String::as_str)
    }
}

pub(super) struct BoardState {
    pub active: bool,
    pub title: Option<String>,
    pub persist_dir: Option<PathBuf>,
    pub messages: Vec<BoardMessage>,
    pub members: BTreeMap<String, MemberEntry>,
    pub channels: BTreeMap<String, ChannelInfo>,
    pub overview: Option<SwarmOverview>,
    channel_history: ChannelHistory,
    persistence_error: Option<String>,
}

#[derive(Default)]
struct ChannelHistory {
    activity: BTreeMap<String, Vec<(u64, bool)>>,
    subscriptions: BTreeMap<String, Vec<SubscriptionChange>>,
}

struct SubscriptionChange {
    seq: u64,
    prev: Option<Vec<String>>,
}

impl BoardState {
    pub fn new(persist_dir: Option<PathBuf>, coordinator_model: String, cwd: PathBuf) -> Self {
        match Self::restore(persist_dir, &coordinator_model, &cwd) {
            Ok(board) => board,
            Err(error) => {
                let error = format!("Could not reopen Swarm board: {error:#}");
                eprintln!("Warning: {error}");
                let mut board = Self::empty(None, coordinator_model, cwd);
                board.persistence_error = Some(error);
                board
            }
        }
    }

    /// Open an existing Swarm board or initialize an empty one if its files are absent.
    pub fn restore(persist_dir: Option<PathBuf>, coordinator_model: &str, cwd: &Path) -> anyhow::Result<Self> {
        let mut board = Self::empty(persist_dir, coordinator_model.into(), cwd.into());
        let Some(dir) = &board.persist_dir else { return Ok(board) };
        let roster_path = dir.join("members.json");
        let log_path = dir.join("board.jsonl");
        let overview = load_view(dir);
        let roster = open_optional(&roster_path)
            .and_then(|file| {
                file.map(|file| serde_json::from_reader(BufReader::new(file)).map_err(io::Error::from)).transpose()
            })
            .with_context(|| format!("reading {}", roster_path.display()))?
            .unwrap_or_else(PersistedRoster::default);
        let messages = read_log(&log_path).with_context(|| format!("reading {}", log_path.display()))?;

        board.active = roster.active
            || roster.title.is_some()
            || !messages.is_empty()
            || roster.members.values().any(|member| member.role == MemberRole::Worker);
        board.title = roster.title;
        board.channels = roster.channels.into_iter().map(|channel| (channel.name.to_owned(), channel)).collect();
        for (name, member) in roster.members {
            let mut entry = member.into_entry(name.to_owned());
            if entry.is_coordinator() {
                entry.model = coordinator_model.into();
                entry.workspace_path = cwd.into();
            }
            board.members.insert(name, entry);
        }
        for msg in &messages {
            board.apply_message(msg);
        }
        board.messages = messages;
        board.overview = overview;
        Ok(board)
    }

    fn empty(persist_dir: Option<PathBuf>, coordinator_model: String, cwd: PathBuf) -> Self {
        let mut members = BTreeMap::new();
        members.insert(
            "coordinator".to_string(),
            MemberEntry {
                name: "coordinator".to_string(),
                role: MemberRole::Coordinator,
                added_by: None,
                brief: String::new(),
                model: coordinator_model,
                workspace_mode: WorkspaceMode::Inherit,
                workspace_path: cwd,
                state: MemberState::Working,
                wake_mode: WakeMode::Mentions,
                wait_since: 0,
                last_read_seq: 0,
                last_post_seq: 0,
                last_post_time: None,
                channels: None,
                session_id: None,
                current_action: None,
                steps: Vec::new(),
                output: None,
                error: None,
                started: Instant::now(),
                finished_ms: None,
                usage: None,
            },
        );
        Self {
            active: false,
            title: None,
            persist_dir,
            messages: Vec::new(),
            members,
            channels: BTreeMap::new(),
            overview: None,
            channel_history: ChannelHistory::default(),
            persistence_error: None,
        }
    }

    pub fn head(&self) -> u64 {
        self.messages.last().map_or(0, |m| m.seq)
    }

    fn is_channel_active_at(&self, name: &str, seq: u64) -> bool {
        match self.channel_history.activity.get(name) {
            Some(changes) => {
                let index = changes.partition_point(|&(at, _)| at <= seq);
                if index == 0 { !changes[0].1 } else { changes[index - 1].1 }
            }
            None => self.channels.get(name).is_some_and(|channel| !channel.archived),
        }
    }

    fn view_at<'a>(&'a self, member: &'a MemberEntry, seq: u64) -> ChannelView<'a> {
        let next_change = self
            .channel_history
            .subscriptions
            .get(&member.name)
            .and_then(|changes| changes.get(changes.partition_point(|change| change.seq <= seq)));
        let stored = next_change.map_or(member.channels.as_deref(), |change| change.prev.as_deref());
        match stored {
            None if member.is_coordinator() || is_observer_name(&member.name) => ChannelView::All,
            channels => ChannelView::Subscribed(channels.unwrap_or_default()),
        }
    }

    fn is_visible(&self, member: &MemberEntry, msg: &BoardMessage) -> bool {
        sees_in(&member.name, self.view_at(member, msg.seq), msg.channel_name(), &msg.agent, &msg.text, |channel| {
            self.is_channel_active_at(channel, msg.seq)
        })
    }

    pub fn post(
        &mut self,
        agent: &str,
        text: String,
        kind: Option<String>,
        channel: Option<String>,
        control: Option<ChannelControl>,
    ) -> Result<BoardMessage, String> {
        if let Some(error) = &self.persistence_error {
            return Err(error.to_owned());
        }
        if text.len() > MAX_POST_BYTES {
            return Err(format!("Board messages are limited to {MAX_POST_BYTES} UTF-8 bytes."));
        }
        if text.trim().is_empty() {
            return Err("Board messages cannot be empty.".into());
        }
        if channel_mentions(&text).iter().any(|ch| ch == MAIN) {
            return Err("`@#main` is refused; use `@all` instead.".into());
        }
        let resolved_channel = channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.members.get(agent).map_or(MAIN, MemberEntry::home_channel));
        if resolved_channel != MAIN {
            let info =
                self.channels.get(resolved_channel).ok_or_else(|| format!("Unknown channel `#{resolved_channel}`."))?;
            if info.archived {
                return Err(format!("Channel `#{resolved_channel}` is archived. Choose an active channel or `main`."));
            }
        }
        let seq = self.head().checked_add(1).ok_or("Swarm board sequence numbers are exhausted.")?;
        let msg = BoardMessage {
            seq,
            agent: agent.to_string(),
            text,
            time: utc_timestamp_now(),
            kind,
            channel: (resolved_channel != MAIN).then(|| resolved_channel.to_string()),
            control,
        };
        self.persist_append(&msg).map_err(|error| format!("Could not append Swarm board message: {error:#}"))?;
        self.active = true;
        self.apply_message(&msg);
        self.messages.push(msg.clone());
        self.persist_members();
        Ok(msg)
    }

    fn apply_message(&mut self, msg: &BoardMessage) {
        if let Some(member) = self.members.get_mut(&msg.agent)
            && msg.seq >= member.last_post_seq
        {
            member.last_post_seq = msg.seq;
            member.last_post_time = Some(msg.time.to_owned());
        }
        let Some(control) = &msg.control else { return };
        match control.op.as_str() {
            "create" => {
                self.channels.insert(
                    control.channel.to_owned(),
                    ChannelInfo {
                        name: control.channel.to_owned(),
                        topic: control.topic.to_owned(),
                        created_by: msg.agent.to_owned(),
                        archived: false,
                    },
                );
                self.channel_history.activity.entry(control.channel.to_owned()).or_default().push((msg.seq, true));
            }
            "archive" => {
                if let Some(channel) = self.channels.get_mut(&control.channel) {
                    channel.archived = true;
                }
                self.channel_history.activity.entry(control.channel.to_owned()).or_default().push((msg.seq, false));
            }
            "subscribe" | "unsubscribe" => {
                for (name, next) in &control.next {
                    if let Some(member) = self.members.get_mut(name) {
                        member.channels.clone_from(next);
                    }
                    if let Some(prev) = control.prev.get(name) {
                        self.channel_history
                            .subscriptions
                            .entry(name.to_owned())
                            .or_default()
                            .push(SubscriptionChange { seq: msg.seq, prev: prev.as_deref().map(<[String]>::to_vec) });
                    }
                }
            }
            _ => {}
        }
    }

    pub fn create_channel(&mut self, creator: &str, name: &str, topic: &str) -> Result<BoardMessage, String> {
        validate_channel_name(name)?;
        if self.channels.contains_key(name) {
            return Err(format!("Channel `#{name}` already exists."));
        }
        let topic = topic.trim();
        if topic.len() > MAX_POST_BYTES {
            return Err(format!("Channel topics are limited to {MAX_POST_BYTES} UTF-8 bytes."));
        }
        let text = if topic.is_empty() {
            format!("[channel] created #{name}")
        } else {
            format!("[channel] created #{name}: {topic}")
        };
        let control = ChannelControl {
            op: "create".into(),
            channel: name.into(),
            topic: topic.into(),
            members: Vec::new(),
            prev: BTreeMap::new(),
            next: BTreeMap::new(),
        };
        self.post(creator, text, Some("control".into()), Some(MAIN.into()), Some(control))
    }

    pub fn archive_channel(&mut self, actor: &str, name: &str) -> Result<BoardMessage, String> {
        let info = self.channels.get(name).ok_or_else(|| format!("Unknown channel `#{name}`."))?;
        if info.archived {
            return Err(format!("Channel `#{name}` is already archived."));
        }
        let control = ChannelControl {
            op: "archive".into(),
            channel: name.into(),
            topic: String::new(),
            members: Vec::new(),
            prev: BTreeMap::new(),
            next: BTreeMap::new(),
        };
        self.post(
            actor,
            format!("[channel] archived #{name}"),
            Some("control".into()),
            Some(MAIN.into()),
            Some(control),
        )
    }

    pub fn update_subscription(
        &mut self,
        actor: &str,
        target: &str,
        channel: &str,
        op: &str,
    ) -> Result<BoardMessage, String> {
        let info = self.channels.get(channel).ok_or_else(|| format!("Unknown channel `#{channel}`."))?;
        if op == "subscribe" && info.archived {
            return Err(format!("Channel `#{channel}` is archived."));
        }
        if !matches!(op, "subscribe" | "unsubscribe") {
            return Err(format!("Unknown subscription operation `{op}`."));
        }
        let member = self.members.get(target).ok_or_else(|| format!("Unknown member `{target}`."))?;
        if !member.state.is_live() {
            return Err(format!("Member `{target}` is killed."));
        }
        let mut next_vec = member.channels.clone().unwrap_or_default();
        if op == "subscribe" {
            if !next_vec.iter().any(|c| c == channel) {
                next_vec.push(channel.to_string());
            }
        } else {
            next_vec.retain(|c| c != channel);
        }
        let control = ChannelControl {
            op: op.into(),
            channel: channel.into(),
            topic: String::new(),
            members: vec![target.to_string()],
            prev: BTreeMap::from([(target.to_string(), member.channels.clone())]),
            next: BTreeMap::from([(target.to_string(), (!next_vec.is_empty()).then_some(next_vec))]),
        };
        self.post(
            actor,
            format!("[channel] {op} @{target} #{channel}"),
            Some("control".into()),
            Some(MAIN.into()),
            Some(control),
        )
    }

    /// Check whether `msg` should wake `member_name` under the member's wake filter.
    pub fn message_wakes_member(&self, msg: &BoardMessage, member_name: &str, wake: WakeMode) -> bool {
        if msg.is_control() || msg.agent == member_name {
            return false;
        }
        let Some(member) = self.members.get(member_name) else {
            return false;
        };
        if !member.state.is_live() {
            return false;
        }
        match wake {
            WakeMode::Mentions => mentions_in(&msg.text, member_name, self.view_at(member, msg.seq), |ch| {
                self.is_channel_active_at(ch, msg.seq)
            }),
            WakeMode::Anything | WakeMode::Working => self.is_visible(member, msg),
        }
    }

    /// Return all messages strictly after `since` that match `member_name`'s wake filter.
    pub fn pending_wake_messages(&self, member_name: &str, since: u64, wake: WakeMode) -> Vec<BoardMessage> {
        let start = self.messages.partition_point(|msg| msg.seq <= since);
        self.messages[start..]
            .iter()
            .filter(|msg| self.message_wakes_member(msg, member_name, wake))
            .take(MAX_READ_MESSAGES)
            .cloned()
            .collect()
    }

    /// Read a page from a member's board view.
    pub fn read(
        &self,
        caller: &str,
        since: Option<u64>,
        limit: Option<usize>,
        seqs: Option<&[u64]>,
        channel_filter: Option<&str>,
    ) -> (Vec<BoardMessage>, u64) {
        let head = self.head();
        let Some(member) = self.members.get(caller) else { return (Vec::new(), head) };
        let cap = limit.unwrap_or(DEFAULT_READ_LIMIT).clamp(1, MAX_READ_MESSAGES);
        let mut selected = Vec::new();
        if let Some(wanted) = seqs {
            let mut wanted = wanted.iter().take(MAX_READ_MESSAGES).copied().collect::<Vec<_>>();
            wanted.sort_unstable();
            wanted.dedup();
            selected.extend(wanted.into_iter().filter_map(|seq| {
                let index = usize::try_from(seq.checked_sub(1)?).ok()?;
                self.messages.get(index).filter(|msg| self.is_visible(member, msg)).cloned()
            }));
        } else {
            let channel = channel_filter.filter(|ch| !ch.is_empty() && *ch != "*");
            let matches =
                |msg: &&BoardMessage| channel.is_none_or(|ch| msg.channel_name() == ch) && self.is_visible(member, msg);
            if let Some(since) = since {
                let start = self.messages.partition_point(|msg| msg.seq <= since);
                selected.extend(self.messages[start..].iter().filter(matches).take(cap).cloned());
            } else {
                selected.extend(self.messages.iter().rev().filter(matches).take(cap).cloned());
                selected.reverse();
            }
        }
        let mut bytes = 0;
        selected.retain(|message| {
            bytes += message.text.len();
            bytes <= MAX_READ_BYTES
        });

        (selected, head)
    }

    pub fn mark_read(&mut self, caller: &str, seq: u64) {
        if let Some(member) = self.members.get_mut(caller)
            && seq > member.last_read_seq
        {
            member.last_read_seq = seq;
            self.persist_members();
        }
    }

    pub fn push_step(&mut self, member: &str, tool: &str, summary: String) {
        let Some(entry) = self.members.get_mut(member) else { return };
        if entry.steps.len() >= MAX_STEPS {
            entry.steps.remove(0);
        }
        entry.current_action = Some(summary.to_owned());
        entry.steps.push(SwarmStep {
            tool: tool.to_string(),
            summary,
            status: SwarmStepStatus::Running,
            duration_ms: None,
        });
    }

    pub fn finish_step(&mut self, member: &str, tool: &str, status: SwarmStepStatus, duration_ms: Option<u64>) {
        let Some(entry) = self.members.get_mut(member) else { return };
        if let Some(step) =
            entry.steps.iter_mut().rev().find(|step| step.tool == tool && step.status == SwarmStepStatus::Running)
        {
            step.status = status;
            step.duration_ms = duration_ms;
        }
        entry.current_action = Some("Thinking…".to_string());
    }

    pub fn set_overview(&mut self, view: SwarmOverview) -> Result<(), String> {
        validate_overview(&view)?;
        if let Some(dir) = &self.persist_dir {
            persist_view(dir, &view)?;
        }
        self.overview = Some(view);
        Ok(())
    }

    pub fn effective_overview(&self, quota_warnings: &[String]) -> Option<SwarmOverview> {
        if !self.active && self.messages.is_empty() {
            return None;
        }
        match &self.overview {
            Some(view) if view.as_of_seq >= self.head() => Some(view.clone()),
            Some(view) if self.members.keys().any(|name| super::channels::is_narrator_name(name)) => Some(view.clone()),
            _ => Some(synthesize_overview(self, quota_warnings)),
        }
    }

    pub fn status_text(&self) -> String {
        let killed_count = self.members.values().filter(|m| m.state == MemberState::Killed).count();
        let title = self.title.as_deref().unwrap_or("Untitled swarm");
        let mut lines = vec![format!(
            "Swarm: {title} (head #{}, {} live, {} killed)",
            self.head(),
            self.members.len().saturating_sub(killed_count),
            killed_count
        )];
        for member in self.members.values() {
            if member.state == MemberState::Killed {
                continue;
            }
            let last_post = if member.last_post_seq > 0 {
                format!("#{} ({})", member.last_post_seq, member.last_post_time.as_deref().unwrap_or(""))
            } else {
                "—".to_string()
            };
            let parked = format!("{} after #{}", member.wake_mode.as_str(), member.wait_since);
            let ch = member.channels.as_deref().map_or_else(
                || {
                    if member.is_coordinator() || is_observer_name(&member.name) {
                        "*".to_string()
                    } else {
                        MAIN.to_string()
                    }
                },
                |list| list.iter().map(|c| format!("#{c}")).collect::<Vec<_>>().join(","),
            );
            let ws = if member.workspace_mode == WorkspaceMode::Inherit {
                "inherit".to_string()
            } else {
                format!("{}:{}", member.workspace_mode.as_str(), member.workspace_path.display())
            };
            lines.push(format!(
                "- {} [{}] state={} model={} ws={} channels={} parked={} read=#{} last_post={}",
                member.name,
                if member.is_coordinator() { "coordinator" } else { "worker" },
                member.state.as_str(),
                member.model,
                ws,
                ch,
                parked,
                member.last_read_seq,
                last_post,
            ));
        }
        lines.join("\n")
    }
}
