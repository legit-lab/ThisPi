//! Small formatting helpers shared by interactive mode (upstream `utils/paths.ts` and friends).

use std::path::{Component, Path, PathBuf};

use crate::config::home_dir;

/// A number as JavaScript prints it: integers without a fraction, others in shortest form.
pub fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 { format!("{}", value as i64) } else { format!("{value}") }
}

fn line_number(value: &serde_json::Value) -> Option<f64> {
    let number = match value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) if !text.trim().is_empty() => text.trim().parse().ok(),
        _ => None,
    };
    number.filter(|number| number.is_finite())
}

/// Upstream `formatReadLineRange`: `:start-end` for numbers or numeric strings, `""` when both are
/// missing or either is malformed. Strict schemas send `null` for omitted arguments.
pub fn format_read_line_range(offset: Option<&serde_json::Value>, limit: Option<&serde_json::Value>) -> String {
    let offset = offset.filter(|value| !value.is_null());
    let limit = limit.filter(|value| !value.is_null());
    if offset.is_none() && limit.is_none() {
        return String::new();
    }
    let Some(start) = offset.map_or(Some(1.0), line_number) else { return String::new() };
    let Some(limit) = limit else { return format!(":{}", js_number(start)) };
    let Some(count) = line_number(limit) else { return String::new() };
    let end = start + count - 1.0;
    if end == 0.0 { format!(":{}", js_number(start)) } else { format!(":{}-{}", js_number(start), js_number(end)) }
}

/// Lexically resolve `path` against `base` (upstream `path.resolve`).
pub fn resolve_lexically(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `file_path` relative to `cwd` when inside it (`.` for `cwd` itself).
pub fn cwd_relative_path(file_path: &Path, cwd: &Path) -> Option<String> {
    let cwd = resolve_lexically(cwd, Path::new("/"));
    let resolved = resolve_lexically(file_path, &cwd);
    let relative = resolved.strip_prefix(&cwd).ok()?;
    let text = relative.display().to_string();
    Some(if text.is_empty() { ".".to_string() } else { text })
}

/// Relative to `cwd` when inside it, else absolute; always with `/` separators.
pub fn format_path_relative_to_cwd_or_absolute(file_path: &Path, cwd: &Path) -> String {
    let absolute = resolve_lexically(file_path, cwd);
    let text = cwd_relative_path(&absolute, cwd).unwrap_or_else(|| absolute.display().to_string());
    text.replace(std::path::MAIN_SEPARATOR, "/")
}

/// Replace the home directory prefix with `~`.
pub fn format_display_path(path: &str) -> String {
    let home = home_dir().display().to_string();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// Compact token counts for the footer: `999`, `1.2k`, `45k`, `1.5M`, `12M`.
pub fn format_tokens(count: u64) -> String {
    let count_f = count as f64;
    match count {
        0..1_000 => count.to_string(),
        1_000..10_000 => format!("{:.1}k", count_f / 1000.0),
        10_000..1_000_000 => format!("{}k", (count_f / 1000.0).round() as u64),
        1_000_000..10_000_000 => format!("{:.1}M", count_f / 1_000_000.0),
        _ => format!("{}M", (count_f / 1_000_000.0).round() as u64),
    }
}

/// Quote a shell argument unless it only has safe characters.
pub fn quote_if_needed(value: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./~:@".contains(c);
    if !value.is_empty() && value.chars().all(safe) {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Resume a saved session from a terminal (upstream `formatResumeCommand`).
pub fn resume_command(session: &crate::agent_session::AgentSession, agent_dir: &Path) -> Option<String> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return None;
    }
    let manager = session.session_manager();
    let file = manager.session_file()?;
    if !manager.is_persisted() || !file.exists() {
        return None;
    }
    let home = crate::resources::brand::default_agent_dir(&home_dir());
    let base = std::env::current_dir().ok()?;
    let agent = resolve_lexically(agent_dir, &base);
    let home = resolve_lexically(&home, &base);
    let profile = (!same_path(&agent, &home)).then_some(agent.as_path());
    let dir = (!manager.uses_default_session_dir(agent_dir)).then_some(manager.session_dir());
    let in_session_dir = file.parent().is_some_and(|parent| same_path(parent, manager.session_dir()));
    let target = if in_session_dir { manager.session_id() } else { file.to_str()? };
    Some(format_resume_command(profile, dir, target))
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

fn format_resume_command(profile: Option<&Path>, session_dir: Option<&Path>, target: &str) -> String {
    let mut args = vec![crate::resources::brand::APP_NAME.to_string()];
    for (flag, path) in [("--agent-dir", profile), ("--session-dir", session_dir)] {
        if let Some(path) = path {
            args.push(flag.into());
            args.push(quote_if_needed(&path.to_string_lossy()));
        }
    }
    args.push("--session".into());
    args.push(quote_if_needed(target));
    args.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbers_like_javascript() {
        assert_eq!(js_number(30.0), "30");
        assert_eq!(js_number(1.5), "1.5");
    }

    #[test]
    fn formats_token_counts() {
        let values = [999, 1_000, 1_234, 9_999, 10_000, 45_499, 999_499, 1_500_000, 12_400_000];
        let formatted: Vec<String> = values.iter().map(|value| format_tokens(*value)).collect();
        assert_eq!(formatted, ["999", "1.0k", "1.2k", "10.0k", "10k", "45k", "999k", "1.5M", "12M"]);
    }

    #[test]
    fn relative_paths_stay_inside_cwd() {
        let cwd = Path::new("/work/project");
        let native = Path::new("src").join("a.rs").display().to_string();
        assert_eq!(cwd_relative_path(Path::new("/work/project/src/a.rs"), cwd), Some(native));
        assert_eq!(cwd_relative_path(Path::new("/work/project"), cwd).as_deref(), Some("."));
        assert_eq!(cwd_relative_path(Path::new("/work/other"), cwd), None);
        assert_eq!(format_path_relative_to_cwd_or_absolute(Path::new("../x"), cwd), "/work/x");
    }

    #[test]
    fn quotes_shell_arguments() {
        assert_eq!(quote_if_needed("/tmp/a.png"), "/tmp/a.png");
        assert_eq!(quote_if_needed("a b"), "'a b'");
        assert_eq!(quote_if_needed("it's"), "'it'\\''s'");
    }

    #[test]
    fn resume_command_keeps_profile_and_explicit_session_path() {
        let app = crate::resources::brand::APP_NAME;
        assert_eq!(format_resume_command(None, None, "my-id"), format!("{app} --session my-id"));
        assert_eq!(
            format_resume_command(Some(Path::new("/my profile")), Some(Path::new("/sessions")), "/elsewhere/a b.jsonl"),
            format!("{app} --agent-dir '/my profile' --session-dir /sessions --session '/elsewhere/a b.jsonl'")
        );
    }
}
