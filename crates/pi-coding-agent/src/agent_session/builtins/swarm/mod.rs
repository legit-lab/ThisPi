//! Native Antigravity-compatible Swarm: coordinator/worker sessions collaborating on a shared
//! message board inside the main `pi` process, activated explicitly via `/swarm`.

mod board;
mod channels;
mod monitor;
mod narrator;
mod prompts;
mod quota;
mod runtime;
mod tools;
mod workspace;

use std::sync::Arc;

pub use self::board::{
    BoardMessage, MemberRole, MemberState, SwarmMemberSnapshot, SwarmSnapshot, SwarmStep, SwarmStepStatus, WakeMode,
    format_duration, single_line_excerpt,
};
pub use self::channels::ChannelInfo;
pub use self::narrator::{
    FeedbackAck, OverviewAttention, OverviewItem, OverviewPhase, OverviewRef, OverviewWorkstream, SwarmOverview,
};
use self::prompts::COORDINATOR_SKILL_PROMPT;
pub use self::quota::ModelQuotaView;
pub(crate) use self::runtime::SwarmRuntime;
pub(crate) use self::tools::SwarmTool;
pub use self::workspace::WorkspaceMode;

use super::super::{AgentSession, lock};

/// Parsed `/swarm` command intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwarmSlashCommand {
    /// Start or drive the swarm coordinator with a user request (`/swarm <task>`).
    Run(String),
    /// Show current swarm roster/status (`/swarm` or `/swarm status`).
    Status,
    /// Show recent board messages (`/swarm board [since]`).
    Board(Option<u64>),
    /// Show the structured Swarm Overview (`/swarm overview`).
    Overview,
    /// Send user feedback/preferences to the narrator (`/swarm feedback <text>`).
    Feedback(String),
    /// Inspect one worker (`/swarm inspect <name>`).
    Inspect(String),
    /// Kill one worker or group (`/swarm kill <name>`).
    Kill(String),
    /// Stop all live workers (`/swarm stop`).
    StopAll,
}

/// Parse `/swarm ...` text into a structured command, or `None` if not `/swarm`.
pub fn parse_swarm_slash(text: &str) -> Option<SwarmSlashCommand> {
    let rest = text.trim().strip_prefix("/swarm")?;
    if rest.is_empty() {
        return Some(SwarmSlashCommand::Status);
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let arg = rest.trim();
    if arg.is_empty() || arg == "status" {
        return Some(SwarmSlashCommand::Status);
    }
    if arg == "stop" {
        return Some(SwarmSlashCommand::StopAll);
    }
    if arg == "board" {
        return Some(SwarmSlashCommand::Board(None));
    }
    if arg == "overview" {
        return Some(SwarmSlashCommand::Overview);
    }
    if let Some(feedback) = arg.strip_prefix("feedback ").map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SwarmSlashCommand::Feedback(feedback.to_string()));
    }
    if let Some(since_raw) = arg.strip_prefix("board ").map(str::trim)
        && let Ok(since) = since_raw.parse::<u64>()
    {
        return Some(SwarmSlashCommand::Board(Some(since)));
    }
    if let Some(target) = arg.strip_prefix("inspect ").map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SwarmSlashCommand::Inspect(target.trim_start_matches('@').to_string()));
    }
    if let Some(target) = arg.strip_prefix("kill ").map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SwarmSlashCommand::Kill(target.trim_start_matches('@').to_string()));
    }
    Some(SwarmSlashCommand::Run(arg.to_string()))
}

impl AgentSession {
    fn swarm_runtime(&self) -> Option<Arc<SwarmRuntime>> {
        lock(&self.builtins).swarm.as_ref().map(|tool| Arc::clone(tool.runtime()))
    }

    /// Register the board tools for an explicit `/swarm <request>` invocation.
    pub fn prepare_swarm_prompt(&self, request: &str) -> Option<String> {
        if ["swarm", "post_message", "read_board", "swarm_wait"].iter().any(|name| !lock(&self.tools).is_allowed(name))
        {
            return None;
        }
        let rt = self.swarm_runtime()?;
        rt.mark_active();
        Some(request.to_owned())
    }

    pub(crate) fn swarm_coordinator_prompt(&self) -> Option<&'static str> {
        self.swarm_runtime().filter(|runtime| runtime.accepts_calls()).map(|_| COORDINATOR_SKILL_PROMPT)
    }

    /// Snapshot of the session's swarm state (workers, board head, recent posts, channels).
    pub fn swarm_snapshot(&self) -> SwarmSnapshot {
        self.swarm_runtime().map_or_else(SwarmSnapshot::default, |rt| rt.snapshot())
    }

    /// Detailed snapshot for one swarm worker by roster name.
    pub fn swarm_member(&self, name: &str) -> Option<SwarmMemberSnapshot> {
        let rt = self.swarm_runtime()?;
        let board = lock(&rt.board);
        board.members.get(name).map(|m| m.snapshot())
    }

    /// Human-readable status text for `/swarm` and `/swarm status`.
    pub fn swarm_status_text(&self) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        let board = lock(&rt.board);
        if !board.active {
            return "No active swarm in this session.\nUse `/swarm <task>` to start a swarm coordinator.".to_string();
        }
        board.status_text()
    }

    /// Human-readable board feed for `/swarm board [since]`.
    pub fn swarm_board_text(&self, since: Option<u64>) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        let board = lock(&rt.board);
        if !board.active && board.messages.is_empty() {
            return "No swarm board messages yet. Use `/swarm <task>` to start a swarm.".to_string();
        }
        let (messages, head) = board.read("coordinator", since, Some(30), None, Some("*"));
        if messages.is_empty() {
            return format!("Board is empty (head #{head}).");
        }
        let mut lines = vec![format!("Swarm Board (head #{head}, showing {}):", messages.len())];
        for msg in messages {
            let ch =
                if msg.channel_name() == channels::MAIN { String::new() } else { format!(" #{}", msg.channel_name()) };
            lines.push(format!("#{} [{}]{} @{}: {}", msg.seq, msg.time, ch, msg.agent, msg.text));
        }
        lines.join("\n")
    }

    /// Human-readable detailed inspection of one worker for `/swarm inspect <name>`.
    pub fn swarm_inspect_text(&self, name: &str) -> String {
        let Some(member) = self.swarm_member(name) else {
            return format!("No swarm member named `@{name}` in this session.");
        };
        let mut lines = vec![
            format!(
                "@{} ({}) · {} · {}",
                member.name,
                member.state.as_str(),
                member.model,
                format_duration(member.elapsed_ms)
            ),
            format!("Workspace: {} ({})", member.workspace_mode.as_str(), member.workspace_path),
        ];
        if !member.brief.is_empty() {
            lines.push(format!("Brief: {}", member.brief));
        }
        if let Some(usage) = member.usage {
            lines.push(format!("Tokens: {} in / {} out", usage.input, usage.output));
        }
        if let Some(action) = &member.current_action {
            lines.push(format!("Current: {action}"));
        }
        if !member.steps.is_empty() {
            lines.push("Activity:".into());
            for step in &member.steps {
                let mark = match step.status {
                    SwarmStepStatus::Running => "◐",
                    SwarmStepStatus::Ok => "✓",
                    SwarmStepStatus::Error => "✗",
                };
                lines.push(format!("  {mark} {}", step.summary));
            }
        }
        if let Some(err) = &member.error {
            lines.push(format!("Error: {err}"));
        } else if let Some(out) = &member.output {
            lines.push(format!("Latest output:\n{out}"));
        }
        lines.join("\n")
    }

    /// Kill a worker or group from `/swarm kill <name>`.
    pub fn swarm_kill_text(&self, name: &str) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        match rt.kill_member("coordinator", name) {
            Ok(killed) => format!("Killed swarm worker(s): {}.", killed.join(", ")),
            Err(err) => format!("Error: {err}"),
        }
    }

    /// Human-readable structured Overview for `/swarm overview`.
    pub fn swarm_overview_text(&self) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        let snap = rt.snapshot();
        match snap.overview {
            Some(view) => narrator::format_overview_text(&view),
            None => "No active swarm in this session.\nUse `/swarm <task>` to start a swarm coordinator.".to_string(),
        }
    }

    /// Submit narrator user feedback/preference for `/swarm feedback <text>`.
    pub fn swarm_feedback_text(&self, feedback: &str) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        match rt.submit_feedback(feedback) {
            Ok(msg) => msg,
            Err(err) => format!("Error: {err}"),
        }
    }

    /// Stop all active workers from `/swarm stop`.
    pub fn swarm_stop_all_text(&self) -> String {
        let Some(rt) = self.swarm_runtime() else {
            return "Swarm built-in extension is disabled.".to_string();
        };
        let count = rt.stop_all_workers();
        self.replace_source_tools(Vec::new(), &crate::agent_session::ToolSource::builtin("swarm"));
        if count == 0 {
            "No live swarm workers were running.".to_string()
        } else {
            format!("Stopped {count} swarm worker(s).")
        }
    }

    pub(super) fn disable_swarm(&self) {
        let tool = lock(&self.builtins).swarm.take();
        if let Some(tool) = tool {
            tool.runtime().dispose_all();
            self.replace_source_tools(Vec::new(), &crate::agent_session::ToolSource::builtin("swarm"));
        }
    }

    /// Dispose any running swarm workers when the owning coordinator session closes.
    pub(crate) fn dispose_swarm(&self) {
        if let Some(rt) = self.swarm_runtime() {
            rt.dispose_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_swarm_slash_commands_cleanly() {
        assert_eq!(parse_swarm_slash("/swarm"), Some(SwarmSlashCommand::Status));
        assert_eq!(parse_swarm_slash("/swarm status"), Some(SwarmSlashCommand::Status));
        assert_eq!(parse_swarm_slash("/swarm board"), Some(SwarmSlashCommand::Board(None)));
        assert_eq!(parse_swarm_slash("/swarm board 12"), Some(SwarmSlashCommand::Board(Some(12))));
        assert_eq!(parse_swarm_slash("/swarm overview"), Some(SwarmSlashCommand::Overview));
        assert_eq!(
            parse_swarm_slash("/swarm feedback put risks first"),
            Some(SwarmSlashCommand::Feedback("put risks first".into()))
        );
        assert_eq!(parse_swarm_slash("/swarm inspect @parser"), Some(SwarmSlashCommand::Inspect("parser".into())));
        assert_eq!(parse_swarm_slash("/swarm kill @parser"), Some(SwarmSlashCommand::Kill("parser".into())));
        assert_eq!(parse_swarm_slash("/swarm stop"), Some(SwarmSlashCommand::StopAll));
        assert_eq!(
            parse_swarm_slash("/swarm refactor the parser and add tests"),
            Some(SwarmSlashCommand::Run("refactor the parser and add tests".into()))
        );
        assert_eq!(parse_swarm_slash("/swarming"), None);
    }
}
