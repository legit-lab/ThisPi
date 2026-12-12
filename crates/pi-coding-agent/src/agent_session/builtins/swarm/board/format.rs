use std::path::{Path, PathBuf};

pub fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

pub fn single_line_excerpt(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match single.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &single[..end]),
        None => single,
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

pub fn summarize_tool_call(tool_name: &str, args: &serde_json::Value) -> String {
    let target = match tool_name {
        "read" | "edit" | "write" => args.get("path").and_then(serde_json::Value::as_str),
        "grep" => args.get("pattern").and_then(serde_json::Value::as_str),
        "find" => args
            .get("pattern")
            .and_then(serde_json::Value::as_str)
            .or_else(|| args.get("path").and_then(serde_json::Value::as_str)),
        "ls" => args.get("path").and_then(serde_json::Value::as_str),
        "bash" | "powershell" => args.get("command").and_then(serde_json::Value::as_str),
        "post_message" => args.get("text").and_then(serde_json::Value::as_str),
        "swarm" => args.get("action").and_then(serde_json::Value::as_str),
        "update_overview" => args.get("headline").and_then(serde_json::Value::as_str),
        _ => args
            .get("path")
            .and_then(serde_json::Value::as_str)
            .or_else(|| args.get("query").and_then(serde_json::Value::as_str)),
    };
    let Some(target) = target.map(str::trim).filter(|text| !text.is_empty()) else {
        return tool_name.to_string();
    };
    format!("{tool_name} {}", single_line_excerpt(target, 44))
}

pub(in crate::agent_session::builtins::swarm) fn utc_timestamp_now() -> String {
    crate::session::ids::iso_timestamp()
}

/// Optional persist directory alongside a persisted session file.
pub fn persist_dir_for_session(session_dir: Option<&Path>, session_id: &str) -> Option<PathBuf> {
    session_dir.map(|dir| dir.join("swarm").join(session_id))
}
