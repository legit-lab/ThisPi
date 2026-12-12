use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Create,
    Update,
    List,
    Get,
    Delete,
    Clear,
    Move,
    AddPhase,
    UpdatePhase,
    SetGoal,
    DeletePhase,
}

const ACTIONS: &[(&str, Action)] = &[
    ("create", Action::Create),
    ("update", Action::Update),
    ("list", Action::List),
    ("get", Action::Get),
    ("delete", Action::Delete),
    ("clear", Action::Clear),
    ("move", Action::Move),
    ("add_phase", Action::AddPhase),
    ("update_phase", Action::UpdatePhase),
    ("set_goal", Action::SetGoal),
    ("delete_phase", Action::DeletePhase),
];

impl Action {
    pub(super) fn parse(args: &Value) -> Result<Self, String> {
        let name = args.get("action").and_then(Value::as_str).unwrap_or_default();
        ACTIONS
            .iter()
            .find_map(|&(key, action)| (key == name).then_some(action))
            .ok_or_else(|| format!("unknown action \"{name}\""))
    }

    pub(super) fn details_name(self) -> &'static str {
        // Older readers accept only the first six actions. The actual action stays in `params`.
        match self {
            Self::Create => "create",
            Self::List => "list",
            Self::Get => "get",
            Self::Delete => "delete",
            Self::Clear => "clear",
            _ => "update",
        }
    }
}

#[derive(Default)]
pub(super) struct Params {
    pub subject: Option<String>,
    pub description: Option<String>,
    pub active_form: Option<String>,
    pub status: Option<String>,
    pub blocked_by: Option<Vec<u64>>,
    pub add_blocked_by: Option<Vec<u64>>,
    pub remove_blocked_by: Option<Vec<u64>>,
    pub owner: Option<String>,
    pub metadata: Option<Map<String, Value>>,
    pub id: Option<u64>,
    pub include_deleted: bool,
    pub tasks: Option<Vec<Value>>,
    pub phase: Option<u64>,
    pub title: Option<String>,
    pub goal: Option<String>,
    pub position: Option<u64>,
}

fn present<'a>(args: &'a Value, name: &str) -> Option<&'a Value> {
    args.get(name).filter(|value| !value.is_null())
}

fn id_of(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.fract() == 0.0 && *number >= 0.0 && *number < u64::MAX as f64)
            .map(|number| number as u64)
    })
}

pub(super) fn prepare(mut args: Value) -> Value {
    let Some(tasks) = args.as_object_mut().and_then(|args| args.get_mut("tasks")) else { return args };
    if let Some(raw) = tasks.as_str()
        && let Ok(parsed @ Value::Array(_)) = serde_json::from_str(raw)
    {
        *tasks = parsed;
    }
    if let Some(items) = tasks.as_array_mut() {
        for item in items {
            if let Some(raw) = item.as_str()
                && let Ok(parsed @ Value::Object(_)) = serde_json::from_str(raw)
            {
                *item = parsed;
            }
        }
    }
    args
}

pub(super) fn parse(args: &Value) -> Result<Params, String> {
    let text = |name| {
        present(args, name)
            .map(|value| {
                value.as_str().map(|text| text.replace("\r\n", "\n")).ok_or_else(|| format!("{name} must be a string"))
            })
            .transpose()
    };
    let number = |name| {
        present(args, name)
            .map(|value| id_of(value).ok_or_else(|| format!("{name} must be a non-negative integer")))
            .transpose()
    };
    let numbers = |name| {
        present(args, name)
            .map(|value| {
                let invalid = || format!("{name} must be an array of task ids");
                value.as_array().ok_or_else(invalid)?.iter().map(|value| id_of(value).ok_or_else(invalid)).collect()
            })
            .transpose()
    };
    let metadata = present(args, "metadata")
        .map(|value| value.as_object().cloned().ok_or("metadata must be an object"))
        .transpose()?;
    let tasks =
        present(args, "tasks").map(|value| value.as_array().cloned().ok_or("tasks must be an array")).transpose()?;
    Ok(Params {
        subject: text("subject")?,
        description: text("description")?,
        active_form: text("activeForm")?,
        status: text("status")?,
        blocked_by: numbers("blockedBy")?,
        add_blocked_by: numbers("addBlockedBy")?,
        remove_blocked_by: numbers("removeBlockedBy")?,
        owner: text("owner")?,
        metadata,
        id: number("id")?,
        include_deleted: present(args, "includeDeleted").and_then(Value::as_bool) == Some(true),
        tasks,
        phase: number("phase")?,
        title: text("title")?,
        goal: text("goal")?,
        position: number("position")?,
    })
}

fn ids(description: &str) -> Value {
    json!({"type": "array", "items": {"type": "number"}, "description": description})
}

pub(super) fn schema() -> Value {
    let actions: Vec<_> = ACTIONS.iter().map(|&(name, _)| name).collect();
    json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": actions},
            "subject": {"type": "string", "description": "Short imperative task; create requires this or tasks"},
            "description": {"type": "string"},
            "activeForm": {"type": "string", "description": "Present-continuous spinner label"},
            "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "deleted"],
                "description": "update sets; list filters; update_phase excludes deleted"},
            "blockedBy": ids("create: prerequisite ids"),
            "addBlockedBy": ids("update: add dependencies"),
            "removeBlockedBy": ids("update: remove dependencies"),
            "owner": {"type": "string"},
            "metadata": {"type": "object", "additionalProperties": true,
                "description": "Null values delete keys on update"},
            "id": {"type": "number", "description": "Required: update/get/delete/move"},
            "includeDeleted": {"type": "boolean", "default": false},
            "tasks": {"type": "array", "description": "Atomic create batch; omit subject; existing dependencies only",
                "items": {"type": "object", "required": ["subject"], "properties": {
                    "subject": {"type": "string", "description": "Short imperative task"},
                    "description": {"type": "string"},
                    "activeForm": {"type": "string", "description": "Present-continuous spinner label"},
                    "blockedBy": ids("Existing prerequisite ids"),
                    "owner": {"type": "string"},
                    "metadata": {"type": "object", "additionalProperties": true},
                    "phase": {"type": "number"}
                }}},
            "phase": {"type": "number", "description": "Phase id; create batch default; update: 0 unassigns"},
            "title": {"type": "string", "description": "add_phase/update_phase title"},
            "goal": {"type": "string", "description": "add_phase/update_phase/set_goal; empty clears"},
            "position": {"type": "number", "description": "1-based task/phase order"}
        },
        "required": ["action"]
    })
}
