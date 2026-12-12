//! Built-in Swarm stall monitor implementing Antigravity's `swarm_monitor` rules without polling LLM tokens.

use std::collections::BTreeSet;
use std::time::Duration;

use super::board::{BoardMessage, BoardState, MemberState};
use super::channels::{MAIN, is_monitor_name, is_narrator_name, is_observer_name, mentions};

const DEFAULT_TICK_SECS: u64 = 180;
const DORMANT_AFTER_IDLE_TICKS: u32 = 5;
const REPEAT_AFTER_TICKS: u32 = 3;
const MAX_ALERTS_PER_STALL: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MonitorDecision {
    NoOp,
    GoDormant(&'static str),
    Post { target: String, text: String },
}

#[derive(Default)]
pub(super) struct MonitorEngine {
    pub dormant: bool,
    last_head: u64,
    idle_ticks: u32,
    last_stall_key: Option<String>,
    ticks_since_alert: u32,
    alerts_for_key: u32,
    repinged: BTreeSet<(String, u64)>,
}

impl MonitorEngine {
    pub fn wake(&mut self) {
        if self.dormant {
            self.dormant = false;
            self.idle_ticks = 0;
        }
    }

    /// Evaluate the current board and roster state on a monitor tick.
    pub fn evaluate(&mut self, board: &BoardState, monitor_name: &str) -> MonitorDecision {
        if !board.active {
            return MonitorDecision::NoOp;
        }
        let head = board.head();
        if head != self.last_head {
            self.last_head = head;
            self.idle_ticks = 0;
            self.last_stall_key = None;
            self.ticks_since_alert = 0;
            self.alerts_for_key = 0;
        }

        // Stop watching once the coordinator posts `[done]`.
        if coordinator_posted_done(board) {
            self.dormant = true;
            return MonitorDecision::GoDormant("coordinator posted [done]");
        }

        // Collect live non-observer members (coordinator + task workers).
        let live_workers: Vec<_> = board
            .members
            .values()
            .filter(|m| m.state.is_live() && !m.is_coordinator() && !is_observer_name(&m.name))
            .collect();

        if live_workers.is_empty() {
            self.dormant = true;
            return MonitorDecision::GoDormant("no live task workers remain");
        }

        // If anyone (coordinator or task worker) is actively working, it is not a stall.
        let anyone_working = board.members.values().any(|m| {
            m.state == MemberState::Working
                && m.name != monitor_name
                && !is_monitor_name(&m.name)
                && !is_narrator_name(&m.name)
        });
        if anyone_working {
            self.idle_ticks = 0;
            return MonitorDecision::NoOp;
        }

        self.idle_ticks = self.idle_ticks.saturating_add(1);

        // Identify the concrete stall cause.
        let candidate = detect_stall(board, &live_workers, &self.repinged);

        let Some(DetectedStall { key: stall_key, target, text, reping: reping_entry }) = candidate else {
            if self.idle_ticks >= DORMANT_AFTER_IDLE_TICKS {
                self.dormant = true;
                return MonitorDecision::GoDormant("board idle for 5 ticks");
            }
            return MonitorDecision::NoOp;
        };

        // Respect Antigravity's anti-repeat cadence: do not repeat the same stall on consecutive ticks,
        // wait 3 ticks before repeating, and stop after 3 alerts for one stall.
        if self.last_stall_key.as_deref() == Some(stall_key.as_str()) {
            self.ticks_since_alert = self.ticks_since_alert.saturating_add(1);
            if self.alerts_for_key >= MAX_ALERTS_PER_STALL {
                if self.idle_ticks >= DORMANT_AFTER_IDLE_TICKS {
                    self.dormant = true;
                    return MonitorDecision::GoDormant("stall alert cap reached");
                }
                return MonitorDecision::NoOp;
            }
            if self.ticks_since_alert < REPEAT_AFTER_TICKS {
                return MonitorDecision::NoOp;
            }
            self.ticks_since_alert = 0;
            self.alerts_for_key = self.alerts_for_key.saturating_add(1);
        } else {
            self.last_stall_key = Some(stall_key);
            self.ticks_since_alert = 0;
            self.alerts_for_key = 1;
        }

        if let Some((member, seq)) = reping_entry {
            self.repinged.insert((member, seq));
        }

        MonitorDecision::Post { target, text }
    }
}

pub(super) fn monitor_tick_interval() -> Duration {
    std::env::var("PI_SWARM_MONITOR_INTERVAL_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|ms| *ms >= 25)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_TICK_SECS))
}

fn coordinator_posted_done(board: &BoardState) -> bool {
    board
        .messages
        .iter()
        .rev()
        .find(|msg| !msg.is_control() && !is_monitor_name(&msg.agent))
        .is_some_and(|msg| msg.agent == "coordinator" && msg.text.to_ascii_lowercase().contains("[done]"))
}

struct DetectedStall {
    key: String,
    target: String,
    text: String,
    reping: Option<(String, u64)>,
}

/// Returns the highest-priority stall cause, if any.
fn detect_stall(
    board: &BoardState,
    live_workers: &[&super::board::MemberEntry],
    repinged: &BTreeSet<(String, u64)>,
) -> Option<DetectedStall> {
    // 1. Check for an unanswered @mention to a waiting/stopped task worker.
    for worker in live_workers {
        let unanswered = board.messages.iter().rev().find(|msg| {
            !msg.is_control()
                && msg.seq > worker.last_post_seq
                && msg.agent != worker.name
                && !is_observer_name(&msg.agent)
                && mentions(&msg.text, &worker.name)
        });
        if let Some(msg) = unanswered {
            let key_pair = (worker.name.clone(), msg.seq);
            if repinged.contains(&key_pair) {
                let text = format!(
                    "@coordinator [stall] @{} did not answer #{} (posted at {}) after re-ping; member may be out of quota — consider switching its model.",
                    worker.name, msg.seq, msg.time
                );
                return Some(DetectedStall {
                    key: format!("escalate:{}:{}", worker.name, msg.seq),
                    target: "coordinator".into(),
                    text,
                    reping: None,
                });
            }
            let text = format!("@{} [stall] #{} is for you.", worker.name, msg.seq);
            return Some(DetectedStall {
                key: format!("reping:{}:{}", worker.name, msg.seq),
                target: worker.name.clone(),
                text,
                reping: Some(key_pair),
            });
        }
    }

    // 2. Check for results or unread posts after coordinator's `last_read_seq` that never named `@coordinator`.
    let coord_read = board.members.get("coordinator").map_or(0, |m| m.last_read_seq);
    let unread: Vec<&BoardMessage> = board
        .messages
        .iter()
        .filter(|msg| {
            !msg.is_control() && msg.seq > coord_read && msg.agent != "coordinator" && !is_observer_name(&msg.agent)
        })
        .collect();
    if let Some(last) = unread.last() {
        let seqs: Vec<String> = unread
            .iter()
            .rev()
            .take(4)
            .rev()
            .map(|msg| {
                let ch =
                    if msg.channel_name() == MAIN { String::new() } else { format!(" in #{}", msg.channel_name()) };
                format!("#{} (@{}{ch})", msg.seq, msg.agent)
            })
            .collect();
        let text = format!(
            "@coordinator [stall] {} went unread/unaddressed; everyone has been waiting since {}.",
            seqs.join(", "),
            last.time
        );
        return Some(DetectedStall {
            key: format!("unread:{}", last.seq),
            target: "coordinator".into(),
            text,
            reping: None,
        });
    }

    // 3. Fallback: everyone is waiting with no active work handed out.
    let head = board.head();
    if head == 0 {
        return None;
    }
    let summary: Vec<String> = live_workers
        .iter()
        .take(6)
        .map(|w| {
            if w.last_post_seq > 0 {
                format!("@{} (#{})", w.name, w.last_post_seq)
            } else {
                format!("@{} (—)", w.name)
            }
        })
        .collect();
    let last_time = board.messages.last().map_or("now", |m| m.time.as_str());
    let text = format!(
        "@coordinator [stall] All live members are waiting since {last_time} (head #{head}): {}.",
        summary.join(", ")
    );
    Some(DetectedStall { key: format!("idle:{head}"), target: "coordinator".into(), text, reping: None })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::agent_session::builtins::swarm::board::{MemberEntry, MemberRole, WakeMode};
    use crate::agent_session::builtins::swarm::workspace::WorkspaceMode;

    fn test_board_with_worker(name: &str, state: MemberState) -> BoardState {
        let mut board = BoardState::new(None, "local/tiny".into(), PathBuf::from("."));
        board.active = true;
        if let Some(coord) = board.members.get_mut("coordinator") {
            coord.state = MemberState::Waiting;
        }
        board.members.insert(
            name.to_owned(),
            MemberEntry {
                name: name.to_owned(),
                role: MemberRole::Worker,
                added_by: Some("coordinator".into()),
                brief: "work".into(),
                model: "local/tiny".into(),
                workspace_mode: WorkspaceMode::Inherit,
                workspace_path: PathBuf::from("."),
                state,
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
        board
    }

    #[test]
    fn repings_unanswered_mention_then_escalates_to_coordinator() {
        let mut board = test_board_with_worker("parser", MemberState::Waiting);
        board.post("coordinator", "@parser fix the AST".into(), None, None, None).unwrap();

        let mut engine = MonitorEngine::default();
        let first = engine.evaluate(&board, "monitor");
        match first {
            MonitorDecision::Post { target, text } => {
                assert_eq!(target, "parser");
                assert!(text.contains("@parser [stall] #1 is for you."), "{text}");
            }
            other => panic!("expected reping, got {other:?}"),
        }

        // Next tick with still no response escalates to coordinator with quota hint.
        let second = engine.evaluate(&board, "monitor");
        match second {
            MonitorDecision::Post { target, text } => {
                assert_eq!(target, "coordinator");
                assert!(text.contains("@parser did not answer #1"), "{text}");
                assert!(text.contains("quota"), "{text}");
            }
            other => panic!("expected escalation, got {other:?}"),
        }

        // Third tick immediately after escalation must stay quiet (anti-repeat cadence).
        assert_eq!(engine.evaluate(&board, "monitor"), MonitorDecision::NoOp);
    }

    #[test]
    fn alerts_coordinator_for_unaddressed_result_and_goes_dormant_on_done() {
        let mut board = test_board_with_worker("parser", MemberState::Waiting);
        board.post("parser", "[done] finished without naming coordinator".into(), None, None, None).unwrap();

        let mut engine = MonitorEngine::default();
        match engine.evaluate(&board, "monitor") {
            MonitorDecision::Post { target, text } => {
                assert_eq!(target, "coordinator");
                assert!(text.contains("#1 (@parser)"), "{text}");
            }
            other => panic!("expected unaddressed result alert, got {other:?}"),
        }

        // Coordinator posts [done] -> monitor goes dormant.
        board.post("coordinator", "[done] all work verified".into(), None, None, None).unwrap();
        assert!(matches!(engine.evaluate(&board, "monitor"), MonitorDecision::GoDormant(_)));
        assert!(engine.dormant);
    }

    #[test]
    fn does_not_flag_stall_while_a_worker_is_working() {
        let mut board = test_board_with_worker("parser", MemberState::Working);
        board.post("coordinator", "@parser build crate".into(), None, None, None).unwrap();
        let mut engine = MonitorEngine::default();
        assert_eq!(engine.evaluate(&board, "monitor"), MonitorDecision::NoOp);
    }
}
