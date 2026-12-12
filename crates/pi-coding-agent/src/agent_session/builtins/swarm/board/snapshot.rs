use pi_ai::Usage;

use super::{BoardMessage, BoardState, MemberEntry, MemberRole, MemberState, SwarmStep, WakeMode};
use crate::agent_session::builtins::swarm::channels::ChannelInfo;
use crate::agent_session::builtins::swarm::narrator::SwarmOverview;
use crate::agent_session::builtins::swarm::workspace::WorkspaceMode;

/// UI-facing snapshot of one swarm member.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmMemberSnapshot {
    pub name: String,
    pub role: MemberRole,
    pub added_by: Option<String>,
    pub brief: String,
    pub model: String,
    pub workspace_mode: WorkspaceMode,
    pub workspace_path: String,
    pub state: MemberState,
    pub wake_mode: WakeMode,
    pub wait_since: u64,
    pub last_read_seq: u64,
    pub last_post_seq: u64,
    pub channels: Vec<String>,
    pub current_action: Option<String>,
    pub steps: Vec<SwarmStep>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub usage: Option<Usage>,
}

/// UI-facing snapshot of the active swarm (for the fullscreen sidebar and `/swarm`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwarmSnapshot {
    pub active: bool,
    pub title: Option<String>,
    pub head: u64,
    pub members: Vec<SwarmMemberSnapshot>,
    pub recent_messages: Vec<BoardMessage>,
    pub channels: Vec<ChannelInfo>,
    pub overview: Option<SwarmOverview>,
    pub quota_warnings: Vec<String>,
}

impl MemberEntry {
    pub fn snapshot(&self) -> SwarmMemberSnapshot {
        let elapsed_ms = self.finished_ms.unwrap_or_else(|| self.started.elapsed().as_millis() as u64);
        SwarmMemberSnapshot {
            name: self.name.to_owned(),
            role: self.role,
            added_by: self.added_by.as_deref().map(str::to_owned),
            brief: self.brief.to_owned(),
            model: self.model.to_owned(),
            workspace_mode: self.workspace_mode,
            workspace_path: self.workspace_path.display().to_string(),
            state: self.state,
            wake_mode: self.wake_mode,
            wait_since: self.wait_since,
            last_read_seq: self.last_read_seq,
            last_post_seq: self.last_post_seq,
            channels: self.channels.as_deref().map(<[String]>::to_vec).unwrap_or_default(),
            current_action: self.current_action.as_deref().map(str::to_owned),
            steps: self.steps.to_vec(),
            output: self.output.as_deref().map(str::to_owned),
            error: self.error.as_deref().map(str::to_owned),
            elapsed_ms,
            usage: self.usage,
        }
    }
}

impl BoardState {
    pub fn snapshot(&self, quota_warnings: Vec<String>) -> SwarmSnapshot {
        let mut members: Vec<SwarmMemberSnapshot> =
            self.members.values().filter(|m| !m.is_coordinator()).map(MemberEntry::snapshot).collect();
        members.sort_by(|left, right| {
            state_rank(left.state).cmp(&state_rank(right.state)).then_with(|| left.name.cmp(&right.name))
        });
        let recent_start = self.messages.len().saturating_sub(40);
        let overview = self.effective_overview(&quota_warnings);
        SwarmSnapshot {
            active: self.active,
            title: self.title.as_deref().map(str::to_owned),
            head: self.head(),
            members,
            recent_messages: self.messages[recent_start..].to_vec(),
            channels: self.channels.values().cloned().collect(),
            overview,
            quota_warnings,
        }
    }
}

fn state_rank(state: MemberState) -> u8 {
    match state {
        MemberState::Working => 0,
        MemberState::Waiting => 1,
        MemberState::Stopped => 2,
        MemberState::Killed => 3,
    }
}
