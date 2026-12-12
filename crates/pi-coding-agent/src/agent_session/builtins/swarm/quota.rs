//! Per-model quota and capacity tracking for Swarm (`quota_remaining`, `quota_resets`, `quota_note`).

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde::Serialize;

const DEFAULT_RESET_WINDOW: Duration = Duration::from_secs(60);
const MAX_NOTE_CHARS: usize = 180;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelQuotaView {
    pub id: String,
    pub current: bool,
    pub quota_remaining: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_resets: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_note: Option<String>,
    pub exhausted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuotaHit {
    pub reset_after: Duration,
    pub note: String,
}

struct ExhaustedEntry {
    reset_at: SystemTime,
    note: String,
    hit_count: u32,
}

#[derive(Default)]
pub(super) struct QuotaTracker {
    exhausted: BTreeMap<String, ExhaustedEntry>,
}

impl QuotaTracker {
    pub fn record_hit(&mut self, model_id: &str, hit: QuotaHit, now: SystemTime) -> String {
        let reset_at = now.checked_add(hit.reset_after).unwrap_or(now);
        let entry = self.exhausted.entry(model_id.to_owned()).or_insert_with(|| ExhaustedEntry {
            reset_at,
            note: hit.note.clone(),
            hit_count: 0,
        });
        entry.reset_at = reset_at;
        entry.note = hit.note;
        entry.hit_count = entry.hit_count.saturating_add(1);
        format_reset_duration(hit.reset_after)
    }

    pub fn prune_expired(&mut self, now: SystemTime) {
        self.exhausted.retain(|_, entry| entry.reset_at > now);
    }

    pub fn check_usable(&mut self, model_id: &str, now: SystemTime) -> Result<(), String> {
        self.prune_expired(now);
        let Some(entry) = self.exhausted.get(model_id) else {
            return Ok(());
        };
        let remaining = entry.reset_at.duration_since(now).unwrap_or_default();
        Err(format!(
            "Model `{model_id}` is currently quota-exhausted ({}; resets in {}). Pick another model from `swarm(action:\"models\")` or wait for quota to reset.",
            entry.note,
            format_reset_duration(remaining)
        ))
    }

    pub fn model_view(&self, model_id: &str, current_model: Option<&str>, now: SystemTime) -> ModelQuotaView {
        let current = current_model == Some(model_id);
        if let Some(entry) = self.exhausted.get(model_id)
            && entry.reset_at > now
        {
            let remaining = entry.reset_at.duration_since(now).unwrap_or_default();
            return ModelQuotaView {
                id: model_id.to_owned(),
                current,
                quota_remaining: "0%".to_owned(),
                quota_resets: Some(format_reset_duration(remaining)),
                quota_note: Some(entry.note.clone()),
                exhausted: true,
            };
        }
        ModelQuotaView {
            id: model_id.to_owned(),
            current,
            quota_remaining: "available".to_owned(),
            quota_resets: None,
            quota_note: None,
            exhausted: false,
        }
    }

    pub fn warnings(&self, now: SystemTime) -> Vec<String> {
        self.exhausted
            .iter()
            .filter_map(|(model, entry)| {
                let remaining = entry.reset_at.duration_since(now).ok()?;
                (!remaining.is_zero()).then(|| {
                    format!(
                        "[quota] {model} exhausted (resets in {}, {} hit{}): {}",
                        format_reset_duration(remaining),
                        entry.hit_count,
                        if entry.hit_count == 1 { "" } else { "s" },
                        entry.note
                    )
                })
            })
            .collect()
    }
}

/// Classify a model/provider error as a quota, rate-limit, or capacity failure.
pub(super) fn classify_quota_error(error: &str) -> Option<QuotaHit> {
    let lower = error.to_ascii_lowercase();
    let is_quota = [
        "quota",
        "rate limit",
        "rate_limit",
        "ratelimit",
        "too many requests",
        "resource_exhausted",
        "resource exhausted",
        "insufficient_quota",
        "capacity",
        "overloaded",
        "429",
        "529",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if !is_quota {
        return None;
    }
    let reset_after = parse_retry_duration(&lower).unwrap_or(DEFAULT_RESET_WINDOW);
    let note = super::board::single_line_excerpt(error.trim(), MAX_NOTE_CHARS);
    Some(QuotaHit { reset_after, note })
}

fn parse_retry_duration(lower: &str) -> Option<Duration> {
    for marker in ["retry after ", "retry-after: ", "try again in ", "resets in ", "reset in ", "wait "] {
        let Some((_, rest)) = lower.split_once(marker) else { continue };
        let token = rest.split_whitespace().next()?;
        let digits_end = token.bytes().take_while(u8::is_ascii_digit).count();
        if digits_end == 0 {
            continue;
        }
        let value = token[..digits_end].parse::<u64>().ok()?;
        let unit = &token[digits_end..];
        let next_word = rest.split_whitespace().nth(1).unwrap_or_default();
        let secs = if unit.starts_with('h') || (unit.is_empty() && next_word.starts_with("hour")) {
            value.saturating_mul(3600)
        } else if unit.starts_with("ms") {
            value.div_ceil(1000).max(1)
        } else if unit.starts_with('m') || (unit.is_empty() && next_word.starts_with("min")) {
            value.saturating_mul(60)
        } else {
            value
        };
        if secs > 0 {
            return Some(Duration::from_secs(secs.min(24 * 3600)));
        }
    }
    None
}

pub(super) fn format_reset_duration(duration: Duration) -> String {
    let secs = duration.as_secs().max(1);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 { format!("{mins}m") } else { format!("{mins}m{rem}s") }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 { format!("{hours}h") } else { format!("{hours}h{mins}m") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_quota_and_rate_limit_errors_with_reset_duration() {
        let hit = classify_quota_error("HTTP 429 Too Many Requests: try again in 2m").unwrap();
        assert_eq!(hit.reset_after, Duration::from_secs(120));

        let hit2 = classify_quota_error("RESOURCE_EXHAUSTED: quota exceeded, retry after 45s").unwrap();
        assert_eq!(hit2.reset_after, Duration::from_secs(45));

        assert!(classify_quota_error("invalid JSON schema in tool arguments").is_none());
    }

    #[test]
    fn blocks_exhausted_models_until_reset_window_expires() {
        let mut tracker = QuotaTracker::default();
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let hit = QuotaHit { reset_after: Duration::from_secs(30), note: "quota exceeded".into() };
        tracker.record_hit("openai/gpt-5", hit, start);

        let err = tracker.check_usable("openai/gpt-5", start + Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("quota-exhausted"), "{err}");
        assert!(err.contains("25s"), "{err}");

        let view = tracker.model_view("openai/gpt-5", None, start + Duration::from_secs(5));
        assert!(view.exhausted);
        assert_eq!(view.quota_remaining, "0%");
        assert_eq!(view.quota_resets.as_deref(), Some("25s"));

        assert!(tracker.check_usable("openai/gpt-5", start + Duration::from_secs(31)).is_ok());
        assert!(!tracker.model_view("openai/gpt-5", None, start + Duration::from_secs(31)).exhausted);
    }
}
