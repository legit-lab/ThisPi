//! Slash command and `@` file completion for the editor (upstream `createBaseAutocompleteProvider`
//! and `core/slash-commands.ts`).

use std::rc::{Rc, Weak};

use pi_tui::autocomplete::CommandEntry;
use pi_tui::fuzzy::fuzzy_filter;
use pi_tui::{AutocompleteItem, CombinedAutocompleteProvider, SlashCommand};

use super::mode::InteractiveMode;
use crate::interactive_components::model_selector::model_search_text;
use crate::resources::source_info::{SourceInfo, SourceScope};

/// Built-in commands: name, description, and argument hint. `{app}` stands for the CLI name.
pub const BUILTIN_SLASH_COMMANDS: &[(&str, &str, Option<&str>)] = &[
    ("settings", "Open settings menu", None),
    ("extensions", "Browse installed extensions and the marketplace", None),
    ("acp", "Manage ACP agents: add custom, edit, install, log in, enable, set default, mode", None),
    ("model", "Select model (opens selector UI)", Some("<provider/model>")),
    ("tree", "Navigate session tree (switch branches)", None),
    ("thinking", "Set thinking level", Some("<level>")),
    ("fast", "Toggle fast mode for models that support it", Some("[on|off]")),
    ("scoped-models", "Enable/disable models for Ctrl+P cycling", None),
    ("export", "Export session (HTML default, or specify path: .html/.jsonl/.md)", None),
    ("import", "Import a JSONL session, preserving its ID and working directory", None),
    ("share", "Share session via a Radius artifact or a GitHub gist", None),
    ("bug", "Report a bug to the pi-rust developers", Some("<description>")),
    ("copy", "Copy last agent message to clipboard", None),
    ("name", "Set session display name", None),
    ("sidebar", "Toggle the workspace sidebar or enter fullscreen", None),
    (
        "swarm",
        "Start or manage an Antigravity-style agent swarm",
        Some("<task|status|board|overview|feedback|inspect|kill|stop>"),
    ),
    ("todos", "Show the current session’s tasks", None),
    ("session", "Show session info and stats", None),
    ("changelog", "Show changelog entries", None),
    ("hotkeys", "Show all keyboard shortcuts", None),
    ("widgets", "Show extension widgets in full, or collapse or expand them", Some("[collapse|expand|auto]")),
    ("diff", "Show uncommitted git changes in the working directory", Some("[--stat] [path]")),
    ("review", "Ask the agent to review the uncommitted git changes", Some("<instructions>")),
    ("context", "Show how the model's context window is used", None),
    ("usage", "Show subscription limits (5-hour, weekly) of logged-in providers", Some("[provider]")),
    ("fork", "Create a new fork from a previous user message", None),
    ("clone", "Duplicate the current session at the current position", None),
    ("trust", "Save project trust decision for future sessions", None),
    ("login", "Configure provider authentication", Some("<provider>")),
    ("logout", "Remove provider authentication", None),
    ("new", "Start a new session", None),
    ("clear", "Clear visible chat and keep the current session context", None),
    ("compact", "Manually compact the session context", None),
    (
        "compactv2",
        "Fast OpenCode v2 cache-preserving compaction",
        Some("[instructions|status|auto|background|thinking|keep|reserve|lead|model|reset]"),
    ),
    ("init", "Write or improve the project's AGENTS.md", Some("<instructions>")),
    ("resume", "Resume another session", None),
    ("undo", "Restore files the agent's edit and write tools changed in the last prompt", None),
    ("retry", "Run the last prompt again on a new branch", None),
    ("mcp", "Manage MCP servers: sign in, reconnect, enable or disable, and change exposure", None),
    ("llama", "Manage llama.cpp router models", None),
    ("reload", "Reload keybindings, extensions, skills, prompts, themes, and context files", None),
    ("quit", "Quit {app}", None),
];

/// `[u]`, `[p:npm:pkg]`, or `[t:git:host/path@ref]` before a description; nothing for built-ins.
fn source_tag(source: &SourceInfo) -> Option<String> {
    if source.source == "builtin" {
        return None;
    }
    let scope = match source.scope {
        SourceScope::User => "u",
        SourceScope::Project => "p",
        SourceScope::Temporary => "t",
    };
    let origin = source.source.trim();
    if matches!(origin, "auto" | "local" | "cli") {
        return Some(scope.to_string());
    }
    if origin.starts_with("npm:") {
        return Some(format!("{scope}:{origin}"));
    }
    if let Some(git) = crate::packages::git_url::parse_git_url(origin) {
        let git_ref = git.git_ref.map(|value| format!("@{value}")).unwrap_or_default();
        return Some(format!("{scope}:git:{}/{}{git_ref}", git.host, git.path));
    }
    Some(scope.to_string())
}

pub(super) fn prefixed_description(description: &str, source: &SourceInfo) -> Option<String> {
    match (source_tag(source), description.is_empty()) {
        (None, true) => None,
        (None, false) => Some(description.to_string()),
        (Some(tag), true) => Some(format!("[{tag}]")),
        (Some(tag), false) => Some(format!("[{tag}] {description}")),
    }
}

fn model_completions(weak: &Weak<InteractiveMode>, prefix: &str) -> Option<Vec<AutocompleteItem>> {
    let session = weak.upgrade()?.session();
    let scoped = session.scoped_models();
    let models = if scoped.is_empty() {
        session.model_runtime().available_models()
    } else {
        scoped.into_iter().map(|scoped| scoped.model).collect()
    };
    if models.is_empty() {
        return None;
    }
    let searchable: Vec<(String, pi_ai::Model)> = models.into_iter().map(|m| (model_search_text(&m), m)).collect();
    let filtered = fuzzy_filter(searchable, prefix, |(text, _)| text.as_str());
    (!filtered.is_empty()).then(|| {
        filtered
            .into_iter()
            .map(|(_, model)| {
                AutocompleteItem::new(format!("{}/{}", model.provider, model.id), model.id.clone())
                    .with_description(model.provider.clone())
            })
            .collect()
    })
}

fn fast_completions(prefix: &str) -> Option<Vec<AutocompleteItem>> {
    let filtered = fuzzy_filter(vec!["on", "off"], prefix, |value: &&str| value);
    (!filtered.is_empty()).then(|| filtered.into_iter().map(|value| AutocompleteItem::new(value, value)).collect())
}

fn compact_v2_completions(prefix: &str) -> Option<Vec<AutocompleteItem>> {
    let items = vec![
        ("status", "Show CompactV2 settings and precompute state"),
        ("help", "Show CompactV2 commands"),
        ("auto on", "Route auto-compaction through CompactV2"),
        ("auto off", "Restore native Pi auto-compaction"),
        ("background on", "Enable background precompute"),
        ("background off", "Disable background precompute"),
        ("thinking low", "Use low thinking for summaries (default)"),
        ("thinking off", "Disable thinking for summaries"),
        ("thinking minimal", "Use minimal thinking for summaries"),
        ("thinking medium", "Use medium thinking for summaries"),
        ("thinking high", "Use high thinking for summaries"),
        ("thinking inherit", "Use active session thinking level"),
        ("keep 15000", "Keep 15000 recent tokens verbatim"),
        ("reserve auto", "Use automatic reserve headroom (15% / min 16k)"),
        ("lead 60000", "Start precompute 60000 tokens before ceiling"),
        ("model inherit", "Summarize with the active model (warm cache)"),
        ("reset", "Reset CompactV2 settings to defaults"),
    ];
    let filtered = fuzzy_filter(items, prefix, |(value, _): &(&str, &str)| value);
    (!filtered.is_empty()).then(|| {
        filtered.into_iter().map(|(value, desc)| AutocompleteItem::new(value, value).with_description(desc)).collect()
    })
}

fn thinking_completions(weak: &Weak<InteractiveMode>, prefix: &str) -> Option<Vec<AutocompleteItem>> {
    let levels: Vec<String> = weak
        .upgrade()?
        .session()
        .available_thinking_levels()
        .into_iter()
        .map(|level| level.as_str().to_string())
        .collect();
    let filtered = fuzzy_filter(levels, prefix, |level: &String| level.as_str());
    (!filtered.is_empty())
        .then(|| filtered.into_iter().map(|level| AutocompleteItem::new(level.clone(), level)).collect())
}

impl InteractiveMode {
    /// Commands, templates, and skills for the editor, plus `@` file search without `fd`.
    pub(super) fn setup_autocomplete_provider(&self) {
        let mut commands: Vec<CommandEntry> = Vec::new();
        // An extension may replace `/mcp` and `/llama`, which belong to built-in extensions, and `/clear`.
        let enabled = |name: &str| match name {
            "mcp" => self.session().builtin_extension_enabled("mcp"),
            "llama" => self.session().builtin_extension_enabled(crate::llama::LLAMA_PROVIDER_ID),
            "clear" => !self.has_extension_command("clear"),
            "swarm" => self.session().builtin_extension_enabled("swarm") && !self.has_extension_command("swarm"),
            "todos" => self.session().builtin_extension_enabled("todo") && !self.has_extension_command("todos"),
            "compactv2" => {
                self.session().builtin_extension_enabled("compactv2") && !self.has_extension_command("compactv2")
            }
            _ => true,
        };
        for (name, description, hint) in BUILTIN_SLASH_COMMANDS.iter().filter(|(name, _, _)| enabled(name)) {
            let description = description.replace("{app}", crate::resources::brand::APP_NAME);
            let mut command = SlashCommand::new(*name, Some(description.as_str()));
            if let Some(hint) = hint {
                command = command.with_argument_hint(*hint);
            }
            let weak = self.weak.clone();
            command = match *name {
                "model" => command.with_argument_completions(move |prefix| model_completions(&weak, prefix)),
                "thinking" => command.with_argument_completions(move |prefix| thinking_completions(&weak, prefix)),
                "fast" => command.with_argument_completions(fast_completions),
                "compactv2" => command.with_argument_completions(compact_v2_completions),
                "login" => command.with_argument_completions(move |prefix| {
                    weak.upgrade().and_then(|mode| mode.login_completions(prefix))
                }),
                "mcp" => command.with_argument_completions(move |prefix| {
                    weak.upgrade().and_then(|mode| mode.mcp_completions(prefix))
                }),
                _ => command,
            };
            commands.push(command.into());
        }
        let session = self.session();
        let services = session.services().clone();
        let resources = services.resources().resources().clone();
        for template in &resources.prompts {
            let mut command = SlashCommand::new(&template.name, None);
            command.description = prefixed_description(&template.description, &template.source_info);
            if let Some(hint) = &template.argument_hint {
                command = command.with_argument_hint(hint.clone());
            }
            commands.push(command.into());
        }
        commands.extend(self.extension_slash_commands());
        let mut skills = std::collections::HashMap::new();
        if session.settings().enable_skill_commands() {
            for skill in &resources.skills {
                let name = format!("skill:{}", skill.name);
                skills.insert(name.clone(), skill.file_path.clone());
                let mut command = SlashCommand::new(name, None);
                command.description = prefixed_description(&skill.description, &skill.source_info);
                commands.push(command.into());
            }
        }
        self.state.borrow_mut().skill_commands = skills;
        let agent_commands = self.acp_slash_commands(&commands);
        commands.extend(agent_commands);
        let cwd = session.cwd().display().to_string();
        let provider = CombinedAutocompleteProvider::new(commands, cwd, None);
        let provider = self.wrap_extension_autocomplete(Rc::new(provider));
        self.editor.set_autocomplete_provider(provider);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(origin: &str, scope: SourceScope) -> SourceInfo {
        crate::resources::source_info::create_synthetic_source_info("", origin, Some(scope), None)
    }

    #[test]
    fn tags_descriptions_with_their_source() {
        assert_eq!(prefixed_description("Review", &source("builtin", SourceScope::User)).as_deref(), Some("Review"));
        assert_eq!(prefixed_description("Review", &source("local", SourceScope::User)).as_deref(), Some("[u] Review"));
        assert_eq!(
            prefixed_description("", &source("npm:pi-tools", SourceScope::Project)).as_deref(),
            Some("[p:npm:pi-tools]")
        );
        assert_eq!(
            prefixed_description("x", &source("git:github.com/a/b@v1", SourceScope::Temporary)).as_deref(),
            Some("[t:git:github.com/a/b@v1] x")
        );
    }
}
