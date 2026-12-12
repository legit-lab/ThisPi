//! Workspace, ThisPi brand header, Todo, and interactive Swarm inspector beside the fullscreen transcript.

use std::rc::Weak;

use pi_tui::{
    Component, MouseResponse, TuiMouseButton, TuiMouseEvent, TuiMouseEventResult, TuiMouseEventType,
    replace_control_characters, truncate_to_width, wrap_text_with_ansi,
};

use super::components::pi_logo::{pi_logo_lines, pi_wordmark, supports_pi_logo};
use super::mode::InteractiveMode;
use super::startup::VERSION;
use crate::agent_session::{
    BoardMessage, MemberState, SwarmMemberSnapshot, SwarmSnapshot, SwarmStepStatus, WorkspaceMode, format_duration,
    single_line_excerpt,
};
use crate::theme::{ThemeColor, theme};

const MAX_OVERVIEW_WORKERS: usize = 10;
const MAX_INSPECTOR_OUTPUT_LINES: usize = 36;
const MAX_BOARD_FEED_MESSAGES: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarView {
    Overview,
    Member(String),
    Board,
    SwarmOverview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarAction {
    InspectMember(String),
    InspectBoard,
    InspectSwarmOverview,
    Back,
}

pub(super) struct Sidebar {
    owner: Weak<InteractiveMode>,
    view: SidebarView,
    hit_rows: Vec<(usize, SidebarAction)>,
}

impl Sidebar {
    pub fn new(owner: Weak<InteractiveMode>) -> Self {
        Self { owner, view: SidebarView::Overview, hit_rows: Vec::new() }
    }

    pub fn show_overview(&mut self) {
        self.view = SidebarView::Overview;
    }

    pub fn inspect_member(&mut self, name: &str) {
        self.view = SidebarView::Member(name.to_string());
    }

    pub fn inspect_board(&mut self) {
        self.view = SidebarView::Board;
    }

    pub fn inspect_summary(&mut self) {
        self.view = SidebarView::SwarmOverview;
    }

    fn render_snapshot(&mut self, snapshot: SidebarSnapshot, width: usize) -> Vec<String> {
        if let SidebarView::Member(name) = &self.view
            && !snapshot.swarm.members.iter().any(|m| m.name == *name)
        {
            self.view = SidebarView::Overview;
        }
        let (lines, hits) = snapshot.render(width, &self.view);
        self.hit_rows = hits;
        lines
    }

    fn activate_row(&mut self, row: usize) -> bool {
        let Some(action) = self.hit_rows.iter().find(|(index, _)| *index == row).map(|(_, a)| a) else {
            return false;
        };
        self.view = match action {
            SidebarAction::InspectMember(name) => SidebarView::Member(name.to_owned()),
            SidebarAction::InspectBoard => SidebarView::Board,
            SidebarAction::InspectSwarmOverview => SidebarView::SwarmOverview,
            SidebarAction::Back => SidebarView::Overview,
        };
        if let Some(mode) = self.owner.upgrade() {
            mode.reset_sidebar_scroll();
        }
        true
    }
}

impl Component for Sidebar {
    fn render(&mut self, width: usize) -> Vec<String> {
        let Some(mode) = self.owner.upgrade() else {
            self.hit_rows.clear();
            return Vec::new();
        };
        let snapshot = SidebarSnapshot::from_mode(&mode);
        self.render_snapshot(snapshot, width)
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        if event.button != TuiMouseButton::Left || event.y < 0 {
            return None;
        }
        let row = event.y as usize;
        match event.kind {
            TuiMouseEventType::Press => self.activate_row(row).then(|| {
                MouseResponse::Handled(TuiMouseEventResult { handled: true, render: Some(true), ..Default::default() })
            }),
            TuiMouseEventType::Click if self.hit_rows.iter().any(|(index, _)| *index == row) => {
                Some(MouseResponse::Handled(TuiMouseEventResult::handled()))
            }
            _ => None,
        }
    }
}

struct TodoRow {
    title: String,
    status: &'static str,
}

enum SidebarRow {
    Styled(String),
    Text(ThemeColor, String),
    Blank,
}

struct SidebarSnapshot {
    workspace: String,
    branch: Option<String>,
    model: Option<(String, String)>,
    agent_status: (&'static str, ThemeColor),
    todos: Vec<TodoRow>,
    swarm: SwarmSnapshot,
}

impl SidebarSnapshot {
    fn from_mode(mode: &InteractiveMode) -> Self {
        let session = mode.session();
        let cwd = session.cwd();
        let workspace = cwd.file_name().map_or_else(|| cwd.to_string_lossy(), |name| name.to_string_lossy());
        let agent_status = if !mode.is_ready() {
            ("Starting", ThemeColor::Warning)
        } else if session.is_compacting() {
            ("Compacting", ThemeColor::Warning)
        } else if session.is_streaming() {
            ("Working", ThemeColor::Accent)
        } else {
            ("Idle", ThemeColor::Muted)
        };
        let todos = session
            .todo_snapshot()
            .into_iter()
            .map(|item| TodoRow {
                title: item.active_form.filter(|_| item.status.as_str() == "in_progress").unwrap_or(item.text),
                status: item.status.as_str(),
            })
            .collect();
        Self {
            workspace: workspace.into_owned(),
            branch: mode.footer_data.borrow_mut().git_branch(),
            model: session.model().map(|model| (model.id, model.provider)),
            agent_status,
            todos,
            swarm: session.swarm_snapshot(),
        }
    }

    fn render(&self, width: usize, view: &SidebarView) -> (Vec<String>, Vec<(usize, SidebarAction)>) {
        if width < 4 {
            return (Vec::new(), Vec::new());
        }
        let inner = width - 2;
        let palette = theme();
        let border = palette.fg(ThemeColor::BorderMuted, "│");
        let mut rows: Vec<(SidebarRow, Option<SidebarAction>)> = Vec::new();

        push_brand_header(&mut rows, inner);

        match view {
            SidebarView::Member(name) => {
                if let Some(member) = self.swarm.members.iter().find(|m| m.name == *name) {
                    self.push_member_inspector(&mut rows, member, inner);
                } else {
                    self.push_overview(&mut rows);
                }
            }
            SidebarView::Board => self.push_board_view(&mut rows, inner),
            SidebarView::SwarmOverview => self.push_swarm_overview_view(&mut rows, inner),
            SidebarView::Overview => self.push_overview(&mut rows),
        }

        let mut lines = Vec::with_capacity(rows.len());
        let mut hits = Vec::new();
        for (row_index, (row, action)) in rows.into_iter().enumerate() {
            if let Some(action) = action {
                hits.push((row_index, action));
            }
            let rendered = match row {
                SidebarRow::Blank => format!("{border} "),
                SidebarRow::Styled(styled) => format!("{border} {}", truncate_to_width(&styled, inner)),
                SidebarRow::Text(color, text) => {
                    let clean = clean_label(&text);
                    format!("{border} {}", palette.fg(color, &truncate_to_width(&clean, inner)))
                }
            };
            lines.push(rendered);
        }
        (lines, hits)
    }

    fn push_overview(&self, rows: &mut Vec<(SidebarRow, Option<SidebarAction>)>) {
        rows.push((SidebarRow::Text(ThemeColor::Accent, "Workspace".into()), None));
        rows.push((SidebarRow::Text(ThemeColor::Text, self.workspace.to_owned()), None));
        if let Some(branch) = &self.branch {
            rows.push((SidebarRow::Text(ThemeColor::Dim, branch.to_owned()), None));
        }

        rows.push((SidebarRow::Text(ThemeColor::Accent, "Model".into()), None));
        match &self.model {
            Some((id, provider)) => {
                rows.push((SidebarRow::Text(ThemeColor::Text, id.to_owned()), None));
                rows.push((SidebarRow::Text(ThemeColor::Dim, provider.to_owned()), None));
            }
            None => rows.push((SidebarRow::Text(ThemeColor::Muted, "No model selected".into()), None)),
        }
        rows.push((SidebarRow::Text(self.agent_status.1, format!("Agent · {}", self.agent_status.0)), None));

        // Swarm section
        rows.push((SidebarRow::Blank, None));
        if !self.swarm.active && self.swarm.members.is_empty() {
            rows.push((SidebarRow::Text(ThemeColor::Accent, "Swarm · Inactive".into()), None));
            rows.push((SidebarRow::Text(ThemeColor::Muted, "Use /swarm <task>".into()), None));
        } else {
            let working = self.swarm.members.iter().filter(|m| m.state == MemberState::Working).count();
            let waiting = self.swarm.members.iter().filter(|m| m.state == MemberState::Waiting).count();
            let heading = match &self.swarm.title {
                Some(title) => format!("Swarm · {}", single_line_excerpt(title, 18)),
                None if working > 0 => format!("Swarm · {working} working"),
                None if waiting > 0 => format!("Swarm · {waiting} waiting"),
                None => format!("Swarm · {} members", self.swarm.members.len()),
            };
            rows.push((SidebarRow::Text(ThemeColor::Accent, heading), None));

            let board_label = format!("⊞ Board · #{} messages →", self.swarm.head);
            rows.push((SidebarRow::Text(ThemeColor::Dim, board_label), Some(SidebarAction::InspectBoard)));

            for member in self.swarm.members.iter().take(MAX_OVERVIEW_WORKERS) {
                let (mark, color) = member_style(member.state);
                let suffix = match member.state {
                    MemberState::Working => format_duration(member.elapsed_ms),
                    MemberState::Waiting => {
                        if member.last_post_seq > 0 {
                            format!("waiting (#{})", member.last_post_seq)
                        } else {
                            "waiting".into()
                        }
                    }
                    MemberState::Stopped => "stopped".into(),
                    MemberState::Killed => "killed".into(),
                };
                rows.push((
                    SidebarRow::Text(color, format!("{mark} @{} · {suffix}", member.name)),
                    Some(SidebarAction::InspectMember(member.name.to_owned())),
                ));

                if let Some(current) = &member.current_action {
                    rows.push((
                        SidebarRow::Text(ThemeColor::Dim, format!("  ↳ {current}")),
                        Some(SidebarAction::InspectMember(member.name.to_owned())),
                    ));
                } else if let Some(last_post) = self.last_post_by(&member.name) {
                    let preview = single_line_excerpt(&last_post.text, 28);
                    rows.push((
                        SidebarRow::Text(ThemeColor::Dim, format!("  #{} {preview}", last_post.seq)),
                        Some(SidebarAction::InspectMember(member.name.to_owned())),
                    ));
                }
            }
            if self.swarm.members.len() > MAX_OVERVIEW_WORKERS {
                rows.push((
                    SidebarRow::Text(
                        ThemeColor::Muted,
                        format!("+{} more (/swarm status)", self.swarm.members.len() - MAX_OVERVIEW_WORKERS),
                    ),
                    None,
                ));
            }
            if let Some(view) = &self.swarm.overview {
                let label = match &view.phase {
                    Some(phase) => format!("◈ Overview · {} →", phase.label),
                    None => "◈ Overview →".into(),
                };
                rows.push((SidebarRow::Text(ThemeColor::Dim, label), Some(SidebarAction::InspectSwarmOverview)));
            }
            if let Some(warning) = self.swarm.quota_warnings.first() {
                rows.push((
                    SidebarRow::Text(ThemeColor::Warning, single_line_excerpt(warning, 30)),
                    Some(SidebarAction::InspectSwarmOverview),
                ));
            }
            rows.push((SidebarRow::Text(ThemeColor::Muted, "Click a worker or Board".into()), None));
        }

        // Todo section
        rows.push((SidebarRow::Blank, None));
        let done = self.todos.iter().filter(|item| item.status == "completed").count();
        let todo_heading = if self.todos.is_empty() {
            "Todo".to_string()
        } else {
            format!("Todo · {done}/{} done", self.todos.len())
        };
        rows.push((SidebarRow::Text(ThemeColor::Accent, todo_heading), None));
        if self.todos.is_empty() {
            rows.push((SidebarRow::Text(ThemeColor::Muted, "No tasks".into()), None));
        } else {
            for item in &self.todos {
                let (mark, color) = match item.status {
                    "completed" => ("✓", ThemeColor::Success),
                    "in_progress" => ("◐", ThemeColor::Warning),
                    _ => ("○", ThemeColor::Text),
                };
                rows.push((SidebarRow::Text(color, format!("{mark} {}", item.title)), None));
            }
        }
    }

    fn push_member_inspector(
        &self,
        rows: &mut Vec<(SidebarRow, Option<SidebarAction>)>,
        member: &SwarmMemberSnapshot,
        inner: usize,
    ) {
        rows.push((SidebarRow::Text(ThemeColor::Accent, "← Back to overview".into()), Some(SidebarAction::Back)));
        rows.push((SidebarRow::Blank, None));

        let (mark, color) = member_style(member.state);
        rows.push((SidebarRow::Text(ThemeColor::Text, format!("@{}", member.name)), None));
        rows.push((
            SidebarRow::Text(
                color,
                format!("{mark} {} · {}", member.state.as_str(), format_duration(member.elapsed_ms)),
            ),
            None,
        ));
        rows.push((SidebarRow::Text(ThemeColor::Dim, member.model.clone()), None));
        if member.workspace_mode != WorkspaceMode::Inherit {
            rows.push((SidebarRow::Text(ThemeColor::Dim, format!("ws: {}", member.workspace_mode.as_str())), None));
        }
        if !member.channels.is_empty() {
            let ch = member.channels.iter().map(|c| format!("#{c}")).collect::<Vec<_>>().join(" ");
            rows.push((SidebarRow::Text(ThemeColor::Dim, format!("ch: {ch}")), None));
        }
        if let Some(usage) = member.usage {
            rows.push((SidebarRow::Text(ThemeColor::Dim, format!("{} in · {} out", usage.input, usage.output)), None));
        }

        if !member.brief.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Accent, "Brief".into()), None));
            for line in wrap_clean(&member.brief, inner).into_iter().take(6) {
                rows.push((SidebarRow::Text(ThemeColor::Text, line), None));
            }
        }

        if let Some(action) = &member.current_action {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Warning, "Now".into()), None));
            for line in wrap_clean(&format!("↳ {action}"), inner).into_iter().take(3) {
                rows.push((SidebarRow::Text(ThemeColor::Text, line), None));
            }
        }

        rows.push((SidebarRow::Blank, None));
        let steps_heading = if member.steps.is_empty() {
            "Activity".to_string()
        } else {
            format!("Activity · {} steps", member.steps.len())
        };
        rows.push((SidebarRow::Text(ThemeColor::Accent, steps_heading), None));
        if member.steps.is_empty() {
            let note = if member.state == MemberState::Working { "Thinking…" } else { "No tool calls yet" };
            rows.push((SidebarRow::Text(ThemeColor::Muted, note.into()), None));
        } else {
            for step in member.steps.iter().rev().take(12).rev() {
                let (s_mark, s_color) = match step.status {
                    SwarmStepStatus::Running => ("◐", ThemeColor::Warning),
                    SwarmStepStatus::Ok => ("✓", ThemeColor::Success),
                    SwarmStepStatus::Error => ("✗", ThemeColor::Error),
                };
                let dur = step.duration_ms.map(|ms| format!(" ({})", format_duration(ms))).unwrap_or_default();
                rows.push((SidebarRow::Text(s_color, format!("{s_mark} {}{dur}", step.summary)), None));
            }
        }

        let posts: Vec<&BoardMessage> =
            self.swarm.recent_messages.iter().filter(|m| m.agent == member.name && !m.is_control()).collect();
        if !posts.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Accent, format!("Board posts · {}", posts.len())), None));
            for post in posts.iter().rev().take(4).rev() {
                rows.push((SidebarRow::Text(ThemeColor::Dim, format!("#{} {}", post.seq, post.time)), None));
                for line in wrap_clean(&post.text, inner).into_iter().take(4) {
                    rows.push((SidebarRow::Text(ThemeColor::Text, line), None));
                }
            }
        }

        if let Some(error) = &member.error {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Error, "Error".into()), None));
            for line in wrap_clean(error, inner).into_iter().take(10) {
                rows.push((SidebarRow::Text(ThemeColor::Error, line), None));
            }
        } else if let Some(output) = &member.output {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Accent, "Latest".into()), None));
            for line in wrap_clean(output, inner).into_iter().take(MAX_INSPECTOR_OUTPUT_LINES) {
                rows.push((SidebarRow::Text(ThemeColor::Dim, line), None));
            }
        }
    }

    fn push_board_view(&self, rows: &mut Vec<(SidebarRow, Option<SidebarAction>)>, inner: usize) {
        rows.push((SidebarRow::Text(ThemeColor::Accent, "← Back to overview".into()), Some(SidebarAction::Back)));
        rows.push((SidebarRow::Blank, None));
        let heading = match &self.swarm.title {
            Some(title) => format!("Board · {}", single_line_excerpt(title, 20)),
            None => format!("Swarm Board · #{}", self.swarm.head),
        };
        rows.push((SidebarRow::Text(ThemeColor::Accent, heading), None));
        if self.swarm.recent_messages.is_empty() {
            rows.push((SidebarRow::Text(ThemeColor::Muted, "No board messages yet".into()), None));
            return;
        }
        let start = self.swarm.recent_messages.len().saturating_sub(MAX_BOARD_FEED_MESSAGES);
        for msg in &self.swarm.recent_messages[start..] {
            let header_color = if msg.agent == "coordinator" { ThemeColor::Accent } else { ThemeColor::Warning };
            let ch = if msg.channel_name() == "main" { String::new() } else { format!(" #{}", msg.channel_name()) };
            rows.push((SidebarRow::Text(header_color, format!("#{}{ch} @{}", msg.seq, msg.agent)), None));
            for line in wrap_clean(&msg.text, inner).into_iter().take(5) {
                rows.push((SidebarRow::Text(ThemeColor::Text, line), None));
            }
        }
    }

    fn push_swarm_overview_view(&self, rows: &mut Vec<(SidebarRow, Option<SidebarAction>)>, inner: usize) {
        rows.push((SidebarRow::Text(ThemeColor::Accent, "← Back to overview".into()), Some(SidebarAction::Back)));
        rows.push((SidebarRow::Blank, None));
        let Some(view) = &self.swarm.overview else {
            rows.push((SidebarRow::Text(ThemeColor::Muted, "No Swarm Overview yet".into()), None));
            return;
        };
        let heading = match &view.phase {
            Some(phase) => format!("Overview · {} ({}/{})", phase.label, phase.index, phase.total),
            None => format!("Swarm Overview · #{}", view.as_of_seq),
        };
        rows.push((SidebarRow::Text(ThemeColor::Accent, heading), None));
        for line in wrap_clean(&view.headline, inner).into_iter().take(4) {
            rows.push((SidebarRow::Text(ThemeColor::Text, line), None));
        }

        if !view.attention.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Warning, format!("Attention · {}", view.attention.len())), None));
            for item in view.attention.iter().take(5) {
                let color = if item.severity == "high" { ThemeColor::Error } else { ThemeColor::Warning };
                rows.push((SidebarRow::Text(color, format!("! [{}] {}", item.kind, item.title)), None));
                if !item.why.is_empty() {
                    for line in wrap_clean(&item.why, inner).into_iter().take(2) {
                        rows.push((SidebarRow::Text(ThemeColor::Dim, line), None));
                    }
                }
            }
        }

        if !view.workstreams.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((
                SidebarRow::Text(ThemeColor::Accent, format!("Workstreams · {}", view.workstreams.len())),
                None,
            ));
            for ws in view.workstreams.iter().take(8) {
                let (mark, color) = match ws.state.as_str() {
                    "done" => ("✓", ThemeColor::Success),
                    "active" | "review" => ("◐", ThemeColor::Warning),
                    "failed" | "blocked" => ("✗", ThemeColor::Error),
                    _ => ("○", ThemeColor::Muted),
                };
                rows.push((SidebarRow::Text(color, format!("{mark} {} [{}]", ws.title, ws.state)), None));
                if !ws.note.is_empty() {
                    rows.push((
                        SidebarRow::Text(ThemeColor::Dim, format!("  {}", single_line_excerpt(&ws.note, 28))),
                        None,
                    ));
                }
            }
        }

        if !view.milestones.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Accent, "Milestones".into()), None));
            for item in view.milestones.iter().rev().take(4).rev() {
                rows.push((
                    SidebarRow::Text(ThemeColor::Success, format!("• {}", single_line_excerpt(&item.text, 30))),
                    None,
                ));
            }
        }

        if !view.risks.is_empty() {
            rows.push((SidebarRow::Blank, None));
            rows.push((SidebarRow::Text(ThemeColor::Warning, "Risks".into()), None));
            for item in view.risks.iter().take(4) {
                rows.push((
                    SidebarRow::Text(ThemeColor::Dim, format!("! {}", single_line_excerpt(&item.text, 30))),
                    None,
                ));
            }
        }

        if let Some(ack) = &view.feedback_ack {
            rows.push((SidebarRow::Blank, None));
            rows.push((
                SidebarRow::Text(
                    ThemeColor::Dim,
                    format!("Feedback #{}: {}", ack.through_seq, single_line_excerpt(&ack.text, 24)),
                ),
                None,
            ));
        }
    }

    fn last_post_by(&self, name: &str) -> Option<&BoardMessage> {
        self.swarm.recent_messages.iter().rev().find(|m| m.agent == name && !m.is_control())
    }
}

fn push_brand_header(rows: &mut Vec<(SidebarRow, Option<SidebarAction>)>, inner: usize) {
    let palette = theme();
    let wordmark = pi_wordmark();
    let version = palette.fg(ThemeColor::Dim, &format!("v{VERSION}"));
    if supports_pi_logo() {
        let [top, bottom] = pi_logo_lines();
        rows.push((SidebarRow::Styled(format!("{top} {wordmark}")), None));
        rows.push((SidebarRow::Styled(format!("{bottom} {version}")), None));
    } else {
        rows.push((SidebarRow::Styled(format!("{wordmark} {version}")), None));
    }
    let rule = "─".repeat(inner.clamp(1, 32));
    rows.push((SidebarRow::Text(ThemeColor::BorderMuted, rule), None));
}

fn member_style(state: MemberState) -> (&'static str, ThemeColor) {
    match state {
        MemberState::Working => ("◐", ThemeColor::Warning),
        MemberState::Waiting => ("○", ThemeColor::Success),
        MemberState::Stopped => ("◌", ThemeColor::Muted),
        MemberState::Killed => ("✗", ThemeColor::Dim),
    }
}

fn clean_label(text: &str) -> String {
    replace_control_characters(&text.replace(['\r', '\n', '\t'], " "))
}

fn wrap_clean(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for raw in text.lines() {
        let cleaned = replace_control_characters(&raw.replace('\t', " "));
        if cleaned.trim().is_empty() {
            continue;
        }
        out.extend(wrap_text_with_ansi(&cleaned, width));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::{MemberRole, SwarmStep};
    use pi_tui::{strip_terminal_sequences, visible_width};

    fn sample_snapshot() -> SidebarSnapshot {
        SidebarSnapshot {
            workspace: "test-workspace\n".into(),
            branch: Some("development\tbranch".into()),
            model: Some(("test-model".into(), "faux".into())),
            agent_status: ("Working", ThemeColor::Accent),
            todos: vec![
                TodoRow { title: "Build panel".into(), status: "completed" },
                TodoRow { title: "Check layout ".to_string() + &"界".repeat(20), status: "in_progress" },
            ],
            swarm: SwarmSnapshot {
                active: true,
                title: Some("parser rewrite".into()),
                head: 4,
                members: vec![SwarmMemberSnapshot {
                    name: "parser".into(),
                    role: MemberRole::Worker,
                    added_by: Some("coordinator".into()),
                    brief: "Fix src/parser.rs and verify parser tests".into(),
                    model: "faux/test-model".into(),
                    workspace_mode: WorkspaceMode::Inherit,
                    workspace_path: "/work".into(),
                    state: MemberState::Working,
                    wake_mode: crate::agent_session::WakeMode::Working,
                    wait_since: 1,
                    last_read_seq: 1,
                    last_post_seq: 3,
                    channels: vec![],
                    current_action: Some("read src/parser.rs".into()),
                    steps: vec![
                        SwarmStep {
                            tool: "grep".into(),
                            summary: "grep parse_expr".into(),
                            status: SwarmStepStatus::Ok,
                            duration_ms: Some(14),
                        },
                        SwarmStep {
                            tool: "read".into(),
                            summary: "read src/parser.rs".into(),
                            status: SwarmStepStatus::Running,
                            duration_ms: None,
                        },
                    ],
                    output: Some("Inspecting expression parser.".into()),
                    error: None,
                    elapsed_ms: 1_500,
                    usage: None,
                }],
                recent_messages: vec![BoardMessage {
                    seq: 3,
                    agent: "parser".into(),
                    text: "@coordinator [checkpoint] parser compiles cleanly".into(),
                    time: "2026-12-11 20:00:00".into(),
                    kind: None,
                    channel: None,
                    control: None,
                }],
                channels: vec![],
                overview: Some(crate::agent_session::SwarmOverview {
                    version: 1,
                    as_of_seq: 4,
                    updated_at: "2026-12-11T20:00:00Z".into(),
                    headline: "Parser rewrite in progress.".into(),
                    phase: Some(crate::agent_session::OverviewPhase { label: "Execution".into(), index: 2, total: 3 }),
                    attention: vec![],
                    workstreams: vec![crate::agent_session::OverviewWorkstream {
                        id: "ws-parser".into(),
                        title: "@parser".into(),
                        owners: vec!["parser".into()],
                        state: "active".into(),
                        note: "Checkpoint posted".into(),
                        refs: vec![crate::agent_session::OverviewRef::seq(3)],
                    }],
                    milestones: vec![],
                    risks: vec![],
                    feedback_ack: None,
                }),
                quota_warnings: vec![],
            },
        }
    }

    #[test]
    fn sidebar_rows_show_brand_version_swarm_and_fit_untrusted_labels() {
        let (lines, hits) = sample_snapshot().render(34, &SidebarView::Overview);
        assert!(lines.iter().all(|line| visible_width(line) <= 34));
        let plain = lines.iter().map(|line| strip_terminal_sequences(line)).collect::<Vec<_>>();
        assert!(plain.iter().all(|line| !line.chars().any(char::is_control)));
        let screen = plain.join("\n");
        for expected in [
            "ThisPi",
            &format!("v{VERSION}"),
            "test-workspace",
            "development",
            "test-model",
            "Agent · Working",
            "Swarm · parser rewrite",
            "Board · #4 messages",
            "◐ @parser",
            "↳ read src/parser.rs",
            "Todo · 1/2 done",
        ] {
            assert!(screen.contains(expected), "{expected} missing from:\n{screen}");
        }
        assert!(hits.iter().any(|(_, action)| *action == SidebarAction::InspectMember("parser".into())));
        assert!(hits.iter().any(|(_, action)| *action == SidebarAction::InspectBoard));
        assert!(hits.iter().any(|(_, action)| *action == SidebarAction::InspectSwarmOverview));
    }

    #[test]
    fn clicking_worker_and_board_opens_live_inspectors_and_back_returns() {
        let mut sidebar = Sidebar::new(Weak::new());
        let _ = sidebar.render_snapshot(sample_snapshot(), 34);
        let worker_row = sidebar
            .hit_rows
            .iter()
            .find_map(|(row, action)| (*action == SidebarAction::InspectMember("parser".into())).then_some(*row))
            .expect("worker row must be clickable");

        let click = TuiMouseEvent {
            kind: TuiMouseEventType::Press,
            button: TuiMouseButton::Left,
            x: 5,
            y: worker_row as i32,
            screen_x: 120,
            screen_y: worker_row as i32,
            width: 34,
            height: 24,
            shift: false,
            alt: false,
            ctrl: false,
            click_count: Some(1),
            wheel_delta: None,
        };
        assert!(sidebar.handle_mouse(&click).is_some());
        assert_eq!(sidebar.view, SidebarView::Member("parser".into()));

        let detail = sidebar
            .render_snapshot(sample_snapshot(), 34)
            .iter()
            .map(|line| strip_terminal_sequences(line))
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "ThisPi",
            &format!("v{VERSION}"),
            "← Back to overview",
            "@parser",
            "◐ working · 1.5s",
            "Activity · 2 steps",
            "✓ grep parse_expr (14ms)",
            "◐ read src/parser.rs",
            "Board posts · 1",
        ] {
            assert!(detail.contains(expected), "{expected} missing from:\n{detail}");
        }

        let back_row = sidebar
            .hit_rows
            .iter()
            .find_map(|(row, action)| (*action == SidebarAction::Back).then_some(*row))
            .expect("back row must be clickable");
        assert!(sidebar.handle_mouse(&TuiMouseEvent { y: back_row as i32, ..click.clone() }).is_some());
        assert_eq!(sidebar.view, SidebarView::Overview);

        // Open Board view by clicking Board row
        let _ = sidebar.render_snapshot(sample_snapshot(), 34);
        let board_row = sidebar
            .hit_rows
            .iter()
            .find_map(|(row, action)| (*action == SidebarAction::InspectBoard).then_some(*row))
            .expect("board row must be clickable");
        assert!(sidebar.handle_mouse(&TuiMouseEvent { y: board_row as i32, ..click }).is_some());
        assert_eq!(sidebar.view, SidebarView::Board);
        let board_screen = sidebar
            .render_snapshot(sample_snapshot(), 34)
            .iter()
            .map(|line| strip_terminal_sequences(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(board_screen.contains("#3 @parser"), "{board_screen}");
        assert!(board_screen.contains("[checkpoint]"), "{board_screen}");

        // Return to overview and open structured Swarm Overview view
        let back_row = sidebar
            .hit_rows
            .iter()
            .find_map(|(row, action)| (*action == SidebarAction::Back).then_some(*row))
            .expect("back row must be clickable");
        assert!(sidebar.handle_mouse(&TuiMouseEvent { y: back_row as i32, ..click.clone() }).is_some());
        let _ = sidebar.render_snapshot(sample_snapshot(), 34);
        let overview_row = sidebar
            .hit_rows
            .iter()
            .find_map(|(row, action)| (*action == SidebarAction::InspectSwarmOverview).then_some(*row))
            .expect("overview row must be clickable");
        assert!(sidebar.handle_mouse(&TuiMouseEvent { y: overview_row as i32, ..click }).is_some());
        assert_eq!(sidebar.view, SidebarView::SwarmOverview);
        let overview_screen = sidebar
            .render_snapshot(sample_snapshot(), 34)
            .iter()
            .map(|line| strip_terminal_sequences(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(overview_screen.contains("Overview · Execution (2/3)"), "{overview_screen}");
        assert!(overview_screen.contains("Parser rewrite in progress."), "{overview_screen}");
        assert!(overview_screen.contains("@parser [active]"), "{overview_screen}");
    }
}
