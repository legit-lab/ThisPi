use std::path::Path;

use serde_json::Value;

use crate::agent_session::AgentSession;
use crate::resources::brand::project_config_path;

const CONFIG: &str = "ext/todo.json";
const SNIPPET: &str = "Track multi-step work";
const GUIDELINES: &[&str] = &[
    "Capture new requirements in todo. Advance pending → in_progress before work → completed immediately when done; deleted is a tombstone. Keep exactly one in_progress, with activeForm. Leave partial, failing, or blocked work in_progress and add a blocker task.",
    "Updates need a mutable field. Dependencies must be acyclic; create prerequisites before dependents. Use phases to group larger plans.",
];

#[derive(PartialEq, Eq)]
pub(super) struct Guidance {
    pub snippet: String,
    pub guidelines: Vec<String>,
}

impl Guidance {
    pub(super) fn load(session: &AgentSession) -> Self {
        let global = read(&session.services().agent_dir.join(CONFIG));
        let project =
            session.settings().is_project_trusted().then(|| read(&project_config_path(session.cwd(), CONFIG)));
        let project_guidance = project.as_ref().and_then(|project| project.get("guidance"));
        let field = |key: &str| match project_guidance {
            Some(Value::Object(project)) => project.get(key).or_else(|| global["guidance"].get(key)),
            Some(_) => None,
            None => global["guidance"].get(key),
        };
        let snippet = field("promptSnippet")
            .and_then(Value::as_str)
            .filter(|snippet| !snippet.trim().is_empty())
            .unwrap_or(SNIPPET)
            .to_owned();
        let guidelines = field("promptGuidelines")
            .and_then(Value::as_array)
            .map(|lines| lines.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
            .filter(|lines| !lines.is_empty())
            .unwrap_or_else(|| GUIDELINES.iter().map(|line| (*line).to_owned()).collect());
        Self { snippet, guidelines }
    }
}

fn read(path: &Path) -> Value {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Value::Null,
        Err(error) => {
            eprintln!("Warning: could not read Todo configuration {}: {error}", path.display());
            return Value::Null;
        }
    };
    match serde_json::from_str(&text) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => {
            eprintln!("Warning: Todo configuration {} must be a JSON object", path.display());
            Value::Null
        }
        Err(error) => {
            eprintln!("Warning: invalid Todo configuration {}: {error}", path.display());
            Value::Null
        }
    }
}
