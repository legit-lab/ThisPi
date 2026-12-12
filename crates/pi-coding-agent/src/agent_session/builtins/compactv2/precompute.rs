//! Background precomputation manager for `builtin:compactv2` (mirrors OpenCode v2 `precompute` / `usePrecomputed`).

use std::sync::Mutex;

use pi_ai::Usage;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::compaction::CompactionResult;
use crate::session::Entry;

use super::super::lock;
use super::flatten::estimate_message_tokens;

pub(super) const CACHE_LIFETIME_MS: i64 = 5 * 60 * 1_000;
pub(super) const CACHE_MARGIN_MS: i64 = 30 * 1_000;
pub(super) const PRECOMPUTED_TAIL_SHARE: f64 = 0.40;
pub(super) const PRECOMPUTE_MAX_FAILURES: u32 = 2;

pub(super) struct PrecomputedEntry {
    pub first_entry_id: String,
    pub keep_entry_id: String,
    pub model_key: String,
    pub tail_limit: u64,
    pub cancel: CancellationToken,
    pub handle: JoinHandle<anyhow::Result<PrecomputedOutcome>>,
}

#[derive(Clone, Debug)]
pub(super) struct PrecomputedOutcome {
    pub summary: String,
    pub tokens_before: u64,
    pub usage: Usage,
    pub details: Option<serde_json::Value>,
}

#[derive(Default)]
struct PrecomputeState {
    held: Option<PrecomputedEntry>,
    failures: u32,
}

#[derive(Default)]
pub(crate) struct CompactV2Runtime {
    state: Mutex<PrecomputeState>,
}

impl CompactV2Runtime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_ready_or_pending(&self) -> Option<(&'static str, String)> {
        let guard = lock(&self.state);
        let held = guard.held.as_ref()?;
        let status = if held.handle.is_finished() { "ready" } else { "running" };
        Some((status, held.keep_entry_id.clone()))
    }

    pub fn should_start(
        &self,
        first_entry_id: &str,
        anchor_entry_id: &str,
        model_key: &str,
        branch: &[&Entry],
    ) -> bool {
        let mut guard = lock(&self.state);
        if guard.failures >= PRECOMPUTE_MAX_FAILURES {
            return false;
        }
        let Some(existing) = guard.held.as_ref() else {
            return true;
        };
        let same_head = existing.first_entry_id == first_entry_id && existing.model_key == model_key;
        let anchor_idx = branch.iter().position(|e| e.id() == existing.keep_entry_id);
        let failed = existing.handle.is_finished() && !same_head;
        if same_head
            && let Some(idx) = anchor_idx
            && tail_entry_tokens(&branch[idx..]) <= existing.tail_limit
            && !failed
        {
            return false;
        }
        if same_head && existing.keep_entry_id == anchor_entry_id {
            return false;
        }
        if let Some(old) = guard.held.take() {
            old.cancel.cancel();
            old.handle.abort();
        }
        true
    }

    pub(super) fn store(&self, entry: PrecomputedEntry) {
        let mut guard = lock(&self.state);
        if let Some(old) = guard.held.replace(entry) {
            old.cancel.cancel();
            old.handle.abort();
        }
    }

    pub fn reset_failures(&self) {
        lock(&self.state).failures = 0;
    }

    pub fn record_failure(&self) {
        let mut guard = lock(&self.state);
        guard.failures = guard.failures.saturating_add(1);
    }

    /// Take a matching held precomputed summary if the branch head still matches and the tail
    /// since `keep_entry_id` is within `tail_limit`.
    pub async fn take_if_usable(
        &self,
        first_entry_id: &str,
        model_key: &str,
        branch: &[&Entry],
        budget: u64,
        cancel: &CancellationToken,
    ) -> Option<CompactionResult> {
        let held = lock(&self.state).held.take()?;
        let keep_idx = branch.iter().position(|e| e.id() == held.keep_entry_id);
        let limit = ((budget as f64) * PRECOMPUTED_TAIL_SHARE) as u64;
        let usable = held.first_entry_id == first_entry_id
            && held.model_key == model_key
            && keep_idx.is_some_and(|idx| tail_entry_tokens(&branch[idx..]) <= limit.min(held.tail_limit));
        if !usable {
            held.cancel.cancel();
            held.handle.abort();
            return None;
        }
        let keep_id = held.keep_entry_id;
        let mut handle = held.handle;
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                held.cancel.cancel();
                handle.abort();
                return None;
            }
            res = &mut handle => res,
        };
        match outcome {
            Ok(Ok(done)) => {
                self.reset_failures();
                Some(CompactionResult {
                    summary: done.summary,
                    first_kept_entry_id: keep_id,
                    tokens_before: done.tokens_before,
                    estimated_tokens_after: None,
                    usage: done.usage,
                    details: done.details,
                })
            }
            _ => {
                self.record_failure();
                None
            }
        }
    }

    pub fn clear(&self) {
        let mut guard = lock(&self.state);
        if let Some(old) = guard.held.take() {
            old.cancel.cancel();
            old.handle.abort();
        }
        guard.failures = 0;
    }
}

pub(super) fn tail_entry_tokens(entries: &[&Entry]) -> u64 {
    entries
        .iter()
        .filter_map(|entry| match entry.data() {
            crate::session::entry::EntryData::Message(msg) => Some(estimate_message_tokens(msg)),
            _ => None,
        })
        .sum()
}

pub(super) fn branch_first_id(branch: &[&Entry]) -> String {
    branch
        .iter()
        .rev()
        .find(|entry| entry.compaction().is_some())
        .or_else(|| branch.first())
        .map_or_else(String::new, |entry| entry.id().to_owned())
}
