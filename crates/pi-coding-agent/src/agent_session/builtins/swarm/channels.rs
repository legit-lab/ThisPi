//! Mentions and channel visibility mirroring Antigravity's `board/mentions.go` and `channels.mjs`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub const MAIN: &str = "main";
pub const ALL: &str = "*";

/// Channel registry entry reconstructed from channel control messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub name: String,
    pub topic: String,
    pub created_by: String,
    pub archived: bool,
}

/// Control payload attached to channel lifecycle board entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelControl {
    pub op: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub topic: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prev: BTreeMap<String, Option<Vec<String>>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub next: BTreeMap<String, Option<Vec<String>>>,
}

fn is_name_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

/// Validate a worker roster name: lowercase, starting with `[a-z0-9]`, up to 24 chars of
/// `[a-z0-9_-]`, never `all`, `coordinator`, or `coordinator-*`.
pub fn validate_worker_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 24 {
        return Err("Worker name must be 1–24 characters of lowercase a-z, 0-9, '-' or '_'.".into());
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!("Worker name `{name}` must start with a lowercase letter or digit."));
    }
    if !bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_') {
        return Err(format!("Worker name `{name}` may contain only lowercase a-z, 0-9, '-' and '_'."));
    }
    if name == "all" || name == "coordinator" || name.starts_with("coordinator-") {
        return Err(format!("Worker name `{name}` is reserved."));
    }
    Ok(())
}

/// Validate a channel name: lowercase `[a-z0-9][a-z0-9_-]{0,23}`, never `main` or `all`.
pub fn validate_channel_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 24 {
        return Err("Channel name must be 1–24 characters of lowercase a-z, 0-9, '-' or '_'.".into());
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!("Channel name `{name}` must start with a lowercase letter or digit."));
    }
    if !bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_') {
        return Err(format!("Channel name `{name}` may contain only lowercase a-z, 0-9, '-' and '_'."));
    }
    if name == MAIN || name == "all" || name == ALL {
        return Err(format!("Channel name `{name}` is reserved."));
    }
    Ok(())
}

/// Whether `lower_text` contains `@<lower_name>` bounded by non-name characters.
fn named_token(lower_text: &str, lower_name: &str) -> bool {
    if lower_name.is_empty() {
        return false;
    }
    let mut offset = 0;
    while let Some(rel) = lower_text[offset..].find('@') {
        let i = offset + rel;
        let preceded_by_name = lower_text[..i].chars().next_back().is_some_and(is_name_char);
        if !preceded_by_name {
            let after_at = &lower_text[i + 1..];
            if let Some(rest) = after_at.strip_prefix(lower_name) {
                let followed_by_name = rest.chars().next().is_some_and(is_name_char);
                if !followed_by_name {
                    return true;
                }
            }
        }
        offset = i + 1;
    }
    false
}

/// Split `<prefix>-<digits>` into its copy prefix, matching `channels.mjs`.
pub fn copy_prefix(name: &str) -> Option<&str> {
    let (prefix, suffix) = name.rsplit_once('-')?;
    (!prefix.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())).then_some(prefix)
}

/// Whether `name` is the special stall-monitor role (`monitor` or `monitor-<N>`).
pub fn is_monitor_name(name: &str) -> bool {
    name == "monitor" || copy_prefix(name) == Some("monitor")
}

/// Whether `name` is the special overview-narrator role (`narrator` or `narrator-<N>`).
pub fn is_narrator_name(name: &str) -> bool {
    name == "narrator" || copy_prefix(name) == Some("narrator")
}

/// Whether `name` is a passive observer role (`monitor*` or `narrator*`) that sees all channels.
pub fn is_observer_name(name: &str) -> bool {
    is_monitor_name(name) || is_narrator_name(name)
}

fn named(lower_text: &str, lower_name: &str) -> bool {
    if named_token(lower_text, lower_name) {
        return true;
    }
    copy_prefix(lower_name).is_some_and(|prefix| named_token(lower_text, prefix))
}

/// Whether `text` addresses `name` directly, via its numbered copy prefix, or via `@all`.
pub fn mentions(text: &str, name: &str) -> bool {
    let lower_text = text.to_lowercase();
    let lower_name = name.to_lowercase();
    named(&lower_text, &lower_name) || named_token(&lower_text, "all")
}

/// Extract `@#channel` references from `text` (`@#main` is kept for validation callers, deduped).
pub fn channel_mentions(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find("@#") {
        let i = offset + rel;
        let preceded = lower[..i].chars().next_back().is_some_and(is_name_char);
        if !preceded {
            let rest = &lower[i + 2..];
            let end = rest.char_indices().find(|(_, ch)| !is_name_char(*ch)).map_or(rest.len(), |(idx, _)| idx);
            let candidate = &rest[..end];
            if (candidate == MAIN || validate_channel_name(candidate).is_ok()) && seen.insert(candidate) {
                out.push(candidate.to_string());
            }
        }
        offset = i + 2;
    }
    out
}

#[derive(Clone, Copy)]
pub(super) enum ChannelView<'a> {
    All,
    Subscribed(&'a [String]),
}

impl ChannelView<'_> {
    fn includes(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Subscribed(channels) => channels.iter().any(|channel| channel == ALL || channel == name),
        }
    }
}

/// Whether `text` calls on `name` considering direct mentions, `@all`, and active `@#channel`.
pub(super) fn mentions_in(
    text: &str,
    name: &str,
    effective: ChannelView<'_>,
    active_channel: impl Fn(&str) -> bool,
) -> bool {
    mentions(text, name)
        || channel_mentions(text).iter().any(|ch| ch != MAIN && effective.includes(ch) && active_channel(ch))
}

/// Whether member `name` with `effective` channels sees a post in `msg_channel` by `sender`.
pub(super) fn sees_in(
    name: &str,
    effective: ChannelView<'_>,
    msg_channel: &str,
    sender: &str,
    text: &str,
    active_channel: impl Fn(&str) -> bool,
) -> bool {
    msg_channel.is_empty()
        || msg_channel == MAIN
        || sender == name
        || effective.includes(msg_channel)
        || mentions_in(text, name, effective, active_channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_match_exact_prefix_and_all_with_word_boundaries() {
        assert!(mentions("@parser fix it", "parser"));
        assert!(mentions("check @PARSER-1 now", "parser-1"));
        assert!(mentions("@parser please run", "parser-2"));
        assert!(!mentions("email foo@parser.com", "parser"));
        assert!(!mentions("@parser-extra hi", "parser"));
        assert!(mentions("@all stop and sync", "verifier"));
    }

    #[test]
    fn channel_mentions_and_visibility_match_antigravity_rules() {
        assert_eq!(channel_mentions("ask @#parser and @#ui-2"), vec!["parser", "ui-2"]);
        let subscribed = ["parser".into()];
        let worker_channels = ChannelView::Subscribed(&subscribed);
        assert!(mentions_in("@#parser is AST stable?", "lexer", worker_channels, |c| c == "parser"));
        assert!(!mentions_in("@#parser is AST stable?", "lexer", worker_channels, |_| false));
        assert!(!mentions_in("@#main hello", "lexer", worker_channels, |_| true));
        assert!(sees_in("lexer", worker_channels, "ui", "other", "@lexer check this", |_| true));
        assert!(!sees_in("lexer", worker_channels, "ui", "other", "unaddressed chatter", |_| true));
    }

    #[test]
    fn validates_worker_and_channel_names() {
        assert!(validate_worker_name("parser").is_ok());
        assert!(validate_worker_name("coder_1-a").is_ok());
        assert!(validate_worker_name("all").is_err());
        assert!(validate_worker_name("coordinator").is_err());
        assert!(validate_worker_name("coordinator-2").is_err());
        assert!(validate_worker_name("Upper").is_err());
        assert!(validate_channel_name("parser").is_ok());
        assert!(validate_channel_name("main").is_err());
        assert!(validate_channel_name("all").is_err());
    }
}
