//! Swarm Narrator overview model (`view.json`), user preference persistence (`prefs.md`),
//! schema validation, and deterministic board-backed overview synthesis.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::board::{BoardState, MemberState, single_line_excerpt, utc_timestamp_now};
use super::channels::{MAIN, is_observer_name};

pub const MAX_VIEW_BYTES: usize = 64 * 1024;
const VALID_STATES: &[&str] = &["queued", "active", "blocked", "review", "done", "failed"];
const VALID_KINDS: &[&str] = &["decision", "failure", "review", "stuck", "quota", "error", "fyi"];
const VALID_SEVERITIES: &[&str] = &["high", "med", "low"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
}

impl OverviewRef {
    pub fn seq(seq: u64) -> Self {
        Self { seq: Some(seq), member: None }
    }

    pub fn member(name: &str) -> Self {
        Self { seq: None, member: Some(name.to_owned()) }
    }

    fn is_valid(&self) -> bool {
        self.seq.is_some_and(|s| s > 0) || self.member.as_deref().is_some_and(|m| !m.trim().is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewPhase {
    pub label: String,
    pub index: u32,
    pub total: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewAttention {
    pub id: String,
    pub kind: String,
    pub severity: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default)]
    pub refs: Vec<OverviewRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewWorkstream {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub owners: Vec<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default)]
    pub refs: Vec<OverviewRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewItem {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub refs: Vec<OverviewRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackAck {
    pub through_seq: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmOverview {
    pub version: u32,
    pub as_of_seq: u64,
    pub updated_at: String,
    pub headline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<OverviewPhase>,
    #[serde(default)]
    pub attention: Vec<OverviewAttention>,
    #[serde(default)]
    pub workstreams: Vec<OverviewWorkstream>,
    #[serde(default)]
    pub milestones: Vec<OverviewItem>,
    #[serde(default)]
    pub risks: Vec<OverviewItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_ack: Option<FeedbackAck>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn sanitize_id(prefix: &str, raw: &str) -> String {
    let mut out = String::with_capacity(40);
    out.push_str(prefix);
    out.push('-');
    for ch in raw.chars() {
        if out.len() >= 40 {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') && out.len() > 1 {
        out.pop();
    }
    if out.is_empty() { "item".to_owned() } else { out }
}

/// Validate a narrator-supplied `SwarmOverview` against Antigravity's `view.json` schema.
pub fn validate_overview(view: &SwarmOverview) -> Result<(), String> {
    if view.version != 1 {
        return Err("`version` must be 1.".into());
    }
    if view.headline.trim().is_empty() {
        return Err("`headline` cannot be empty.".into());
    }
    for item in &view.attention {
        if !valid_id(&item.id) {
            return Err(format!("Invalid attention id `{}` (must match ^[a-z0-9-]{{1,40}}$).", item.id));
        }
        if !VALID_KINDS.contains(&item.kind.as_str()) {
            return Err(format!("Invalid attention kind `{}`.", item.kind));
        }
        if !VALID_SEVERITIES.contains(&item.severity.as_str()) {
            return Err(format!("Invalid attention severity `{}`.", item.severity));
        }
        if !item.refs.iter().any(OverviewRef::is_valid) {
            return Err(format!("Attention item `{}` must cite at least one #seq or member.", item.id));
        }
    }
    for ws in &view.workstreams {
        if !valid_id(&ws.id) {
            return Err(format!("Invalid workstream id `{}`.", ws.id));
        }
        if !VALID_STATES.contains(&ws.state.as_str()) {
            return Err(format!("Invalid workstream state `{}`.", ws.state));
        }
        if !ws.refs.iter().any(OverviewRef::is_valid) {
            return Err(format!("Workstream `{}` must cite at least one #seq or member.", ws.id));
        }
    }
    for item in view.milestones.iter().chain(&view.risks) {
        if !valid_id(&item.id) {
            return Err(format!("Invalid item id `{}`.", item.id));
        }
        if !item.refs.iter().any(OverviewRef::is_valid) {
            return Err(format!("Item `{}` must cite at least one #seq or member.", item.id));
        }
    }
    let bytes = serde_json::to_vec(view).map_err(|err| err.to_string())?;
    if bytes.len() > MAX_VIEW_BYTES {
        return Err(format!("view.json exceeds the {MAX_VIEW_BYTES}-byte limit ({} bytes).", bytes.len()));
    }
    Ok(())
}

/// Atomically write `view.json` to the swarm persistence directory.
pub fn persist_view(dir: &Path, view: &SwarmOverview) -> Result<(), String> {
    validate_overview(view)?;
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let bytes = serde_json::to_vec_pretty(view).map_err(|err| err.to_string())?;
    if bytes.len() > MAX_VIEW_BYTES {
        return Err(format!("Formatted view.json exceeds {MAX_VIEW_BYTES} bytes."));
    }
    let target = dir.join("view.json");
    let temporary = dir.join(format!(".view-{}.tmp", std::process::id()));
    std::fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
    std::fs::rename(&temporary, &target).map_err(|err| {
        if let Err(cleanup_err) = std::fs::remove_file(&temporary) {
            return format!("{err} (cleanup failed: {cleanup_err})");
        }
        err.to_string()
    })
}

/// Load a validated `view.json` if present and within the 64 KB size limit.
pub fn load_view(dir: &Path) -> Option<SwarmOverview> {
    let path = dir.join("view.json");
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() as usize > MAX_VIEW_BYTES {
        return None;
    }
    let raw = std::fs::read(&path).ok()?;
    let view: SwarmOverview = serde_json::from_slice(&raw).ok()?;
    validate_overview(&view).ok()?;
    Some(view)
}

/// Append one user preference bullet to `prefs.md`.
pub fn append_pref(dir: &Path, feedback: &str) -> Result<(), String> {
    let trimmed = feedback.trim();
    if trimmed.is_empty() {
        return Err("Feedback cannot be empty.".into());
    }
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let mut file =
        OpenOptions::new().create(true).append(true).open(dir.join("prefs.md")).map_err(|err| err.to_string())?;
    writeln!(file, "- {}", single_line_excerpt(trimmed, 400)).map_err(|err| err.to_string())
}

pub fn load_prefs(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("prefs.md")).ok().filter(|s| !s.trim().is_empty())
}

/// Synthesize a citation-backed `SwarmOverview` directly from live board state whenever the
/// narrator has not yet written a newer `view.json`.
pub(super) fn synthesize_overview(board: &BoardState, quota_warnings: &[String]) -> SwarmOverview {
    let head = board.head();
    let mut workstreams = Vec::new();
    let mut attention = Vec::new();
    let mut milestones = Vec::new();
    let mut risks = Vec::new();

    let mut active_count = 0usize;
    let mut done_count = 0usize;
    let mut total_workers = 0usize;

    for member in board.members.values() {
        if member.is_coordinator() || is_observer_name(&member.name) {
            continue;
        }
        total_workers += 1;
        let last_msg = board.messages.iter().rev().find(|m| m.agent == member.name && !m.is_control());
        let last_lower = last_msg.map(|m| m.text.to_ascii_lowercase()).unwrap_or_default();

        let state = if let Some(err) = &member.error {
            let err_lower = err.to_ascii_lowercase();
            let kind = if err_lower.contains("quota") || err_lower.contains("429") || err_lower.contains("rate limit") {
                "quota"
            } else {
                "error"
            };
            attention.push(OverviewAttention {
                id: sanitize_id("att", &member.name),
                kind: kind.to_owned(),
                severity: "high".to_owned(),
                title: format!("@{} hit {}", member.name, if kind == "quota" { "quota limit" } else { "error" }),
                why: single_line_excerpt(err, 120),
                refs: vec![OverviewRef::member(&member.name)],
            });
            if kind == "quota" { "blocked" } else { "failed" }
        } else if last_lower.contains("[done]") {
            done_count += 1;
            "done"
        } else if last_lower.contains("[blocked]") {
            "blocked"
        } else if member.state == MemberState::Working {
            active_count += 1;
            "active"
        } else if member.state == MemberState::Killed {
            if last_lower.contains("[done]") { "done" } else { "queued" }
        } else {
            "queued"
        };

        let ch_note =
            if member.home_channel() == MAIN { String::new() } else { format!(" (#{})", member.home_channel()) };
        let note = match last_msg {
            Some(msg) => format!("{}{ch_note}", single_line_excerpt(&msg.text, 72)),
            None if !member.brief.is_empty() => format!("{}{ch_note}", single_line_excerpt(&member.brief, 72)),
            None => format!("Waiting{ch_note}"),
        };
        let mut refs = vec![OverviewRef::member(&member.name)];
        if let Some(msg) = last_msg {
            refs.push(OverviewRef::seq(msg.seq));
        }
        workstreams.push(OverviewWorkstream {
            id: sanitize_id("ws", &member.name),
            title: format!("@{}", member.name),
            owners: vec![member.name.clone()],
            state: state.to_owned(),
            note,
            refs,
        });
    }

    for msg in board.messages.iter().rev().take(40).rev() {
        if msg.is_control() {
            continue;
        }
        let lower = msg.text.to_ascii_lowercase();
        if lower.contains("[done]") || lower.contains("[checkpoint]") {
            milestones.push(OverviewItem {
                id: format!("m-{}", msg.seq),
                text: format!("@{}: {}", msg.agent, single_line_excerpt(&msg.text, 90)),
                refs: vec![OverviewRef::seq(msg.seq)],
            });
        } else if lower.contains("[stall]") {
            attention.push(OverviewAttention {
                id: format!("att-stall-{}", msg.seq),
                kind: "stuck".to_owned(),
                severity: "high".to_owned(),
                title: format!("Stall reported at #{}", msg.seq),
                why: single_line_excerpt(&msg.text, 120),
                refs: vec![OverviewRef::seq(msg.seq)],
            });
        } else if lower.contains("[quota]") {
            risks.push(OverviewItem {
                id: format!("r-quota-{}", msg.seq),
                text: single_line_excerpt(&msg.text, 100),
                refs: vec![OverviewRef::seq(msg.seq)],
            });
        }
    }
    if milestones.len() > 6 {
        milestones.drain(0..milestones.len() - 6);
    }

    for (idx, warning) in quota_warnings.iter().enumerate() {
        if risks.iter().all(|r| !r.text.contains(warning.as_str())) {
            risks.push(OverviewItem {
                id: format!("r-q-{idx}"),
                text: single_line_excerpt(warning, 100),
                refs: vec![OverviewRef::member("coordinator")],
            });
        }
    }

    let title = board.title.as_deref().unwrap_or("Active swarm");
    let headline = if total_workers == 0 {
        format!("{title}; coordinator active, no workers assigned yet.")
    } else if done_count == total_workers && active_count == 0 {
        format!("{title}; all {total_workers} workstreams posted [done].")
    } else {
        format!("{title}; {active_count} active, {done_count}/{total_workers} done.")
    };

    let phase = if total_workers == 0 {
        Some(OverviewPhase { label: "Setup".into(), index: 1, total: 3 })
    } else if done_count == total_workers && active_count == 0 {
        Some(OverviewPhase { label: "Complete".into(), index: 3, total: 3 })
    } else {
        Some(OverviewPhase { label: "Execution".into(), index: 2, total: 3 })
    };

    SwarmOverview {
        version: 1,
        as_of_seq: head,
        updated_at: utc_timestamp_now(),
        headline,
        phase,
        attention,
        workstreams,
        milestones,
        risks,
        feedback_ack: None,
    }
}

/// Format an overview as concise text for `/swarm overview`.
pub fn format_overview_text(view: &SwarmOverview) -> String {
    let mut lines = vec![format!("Swarm Overview (as of #{}, {})", view.as_of_seq, view.updated_at)];
    lines.push(view.headline.clone());
    if let Some(phase) = &view.phase {
        lines.push(format!("Phase {}/{}: {}", phase.index, phase.total, phase.label));
    }
    if !view.attention.is_empty() {
        lines.push("Attention:".into());
        for item in &view.attention {
            lines.push(format!("  - [{} / {}] {} — {}", item.severity, item.kind, item.title, item.why));
        }
    }
    if !view.workstreams.is_empty() {
        lines.push("Workstreams:".into());
        for ws in &view.workstreams {
            let owners = if ws.owners.is_empty() { String::new() } else { format!(" ({})", ws.owners.join(", ")) };
            lines.push(format!("  - [{}] {}{owners}: {}", ws.state, ws.title, ws.note));
        }
    }
    if !view.milestones.is_empty() {
        lines.push("Milestones:".into());
        for item in &view.milestones {
            lines.push(format!("  - {}", item.text));
        }
    }
    if !view.risks.is_empty() {
        lines.push("Risks:".into());
        for item in &view.risks {
            lines.push(format!("  - {}", item.text));
        }
    }
    if let Some(ack) = &view.feedback_ack {
        lines.push(format!("Feedback ack (#{}): {}", ack.through_seq, ack.text));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> SwarmOverview {
        SwarmOverview {
            version: 1,
            as_of_seq: 4,
            updated_at: "2026-12-11T22:00:00Z".into(),
            headline: "Parser rewrite in progress.".into(),
            phase: Some(OverviewPhase { label: "Execution".into(), index: 2, total: 3 }),
            attention: vec![OverviewAttention {
                id: "att-1".into(),
                kind: "decision".into(),
                severity: "high".into(),
                title: "Choose AST node layout".into(),
                why: "Parser and verifier disagree".into(),
                refs: vec![OverviewRef::seq(3)],
            }],
            workstreams: vec![OverviewWorkstream {
                id: "ws-parser".into(),
                title: "Parser".into(),
                owners: vec!["parser".into()],
                state: "active".into(),
                note: "Implementing lexer".into(),
                refs: vec![OverviewRef::seq(1)],
            }],
            milestones: vec![OverviewItem {
                id: "m-2".into(),
                text: "Lexer passed unit tests".into(),
                refs: vec![OverviewRef::seq(2)],
            }],
            risks: Vec::new(),
            feedback_ack: None,
        }
    }

    #[test]
    fn persists_and_validates_view_json_and_rejects_uncited_items() {
        let dir = tempfile::tempdir().unwrap();
        let valid = sample_view();
        persist_view(dir.path(), &valid).unwrap();
        assert_eq!(load_view(dir.path()).as_ref(), Some(&valid));

        let mut bad = valid;
        bad.attention[0].refs.clear();
        assert!(validate_overview(&bad).is_err());
    }

    #[test]
    fn appends_and_reads_user_preferences() {
        let dir = tempfile::tempdir().unwrap();
        append_pref(dir.path(), "Keep overview concise with risks first").unwrap();
        let prefs = load_prefs(dir.path()).unwrap();
        assert!(prefs.contains("Keep overview concise"));
    }
}
