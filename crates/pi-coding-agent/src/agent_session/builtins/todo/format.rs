use super::{TodoItem, TodoState, TodoStatus};

pub(super) fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\x1b' | '\u{9b}' | '\u{9d}' => {
                let kind = match character {
                    '\u{9b}' => Some('['),
                    '\u{9d}' => Some(']'),
                    _ => chars.next(),
                };
                match kind {
                    Some('[') => {
                        for character in chars.by_ref() {
                            if ('@'..='~').contains(&character) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        while let Some(character) = chars.next() {
                            if character == '\x07' || character == '\u{9c}' {
                                break;
                            }
                            if character == '\x1b' {
                                chars.next_if_eq(&'\\');
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => out.push(' '),
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            character if character.is_control() => {}
            character => out.push(character),
        }
    }
    out
}

fn dependencies(ids: &[u64], separator: &str) -> String {
    ids.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(separator)
}

fn line(task: &TodoItem, prefix: &str, indentation: &str) -> String {
    let form = match (&task.active_form, task.status) {
        (Some(form), TodoStatus::InProgress) => format!(" ({})", sanitize(form)),
        _ => String::new(),
    };
    let blocked = if task.blocked_by.is_empty() {
        String::new()
    } else {
        format!("{indentation}⛓ {}", dependencies(&task.blocked_by, ","))
    };
    format!("{prefix} #{} {}{form}{blocked}", task.id, sanitize(&task.text))
}

pub(super) fn list<'a>(state: &TodoState, tasks: impl Iterator<Item = &'a TodoItem>) -> String {
    let tasks: Vec<_> = tasks.collect();
    if tasks.is_empty() {
        return "No tasks".into();
    }
    let row = |task: &&TodoItem| line(task, &format!("[{}]", task.status.as_str()), " ");
    if state.phases.is_empty() {
        return tasks.iter().map(row).collect::<Vec<_>>().join("\n");
    }
    let mut lines = Vec::new();
    for phase in &state.phases {
        let goal = phase.goal.as_deref().map_or_else(String::new, |goal| format!(" · goal: {}", sanitize(goal)));
        lines.push(format!("── P{} {} [{}]{goal} ──", phase.id, sanitize(&phase.title), phase.status.as_str()));
        lines.extend(tasks.iter().filter(|task| task.phase == Some(phase.id)).map(row));
    }
    if tasks.iter().any(|task| task.phase.is_none()) {
        lines.push("── No phase ──".into());
        lines.extend(tasks.iter().filter(|task| task.phase.is_none()).map(row));
    }
    lines.join("\n")
}

pub(super) fn get(state: &TodoState, task: &TodoItem) -> String {
    let mut lines = vec![format!("#{} [{}] {}", task.id, task.status.as_str(), sanitize(&task.text))];
    for (label, value) in [("description", &task.description), ("activeForm", &task.active_form)] {
        if let Some(value) = value {
            lines.push(format!("  {label}: {}", sanitize(value)));
        }
    }
    if !task.blocked_by.is_empty() {
        lines.push(format!("  blockedBy: {}", dependencies(&task.blocked_by, ", ")));
    }
    let blocks: Vec<_> =
        state.tasks.iter().filter(|item| item.blocked_by.contains(&task.id)).map(|item| item.id).collect();
    if !blocks.is_empty() {
        lines.push(format!("  blocks: {}", dependencies(&blocks, ", ")));
    }
    if let Some(owner) = &task.owner {
        lines.push(format!("  owner: {}", sanitize(owner)));
    }
    if let Some(phase) = task.phase.and_then(|id| state.phase(id)) {
        lines.push(format!("  phase: P{} {}", phase.id, sanitize(&phase.title)));
    }
    lines.join("\n")
}

pub(super) fn grouped(state: &TodoState) -> String {
    let rows = |status| state.visible_items().filter(move |task| task.status == status);
    let total = state.visible_items().count();
    if total == 0 {
        return "No todos yet. Ask the agent to add some!".into();
    }
    let done = rows(TodoStatus::Completed).count();
    let active = rows(TodoStatus::InProgress).count();
    let pending = rows(TodoStatus::Pending).count();
    let header = [
        (done > 0).then(|| format!("{done}/{total} completed")),
        (active > 0).then(|| format!("{active} in progress")),
        (pending > 0).then(|| format!("{pending} pending")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut lines = vec![header];
    for (status, title, prefix) in [
        (TodoStatus::Pending, "── Pending ──", "  ○"),
        (TodoStatus::InProgress, "── In Progress ──", "  ◐"),
        (TodoStatus::Completed, "── Completed ──", "  ✓"),
    ] {
        let mut tasks = rows(status).peekable();
        if tasks.peek().is_some() {
            lines.push(title.into());
            lines.extend(tasks.map(|task| line(task, prefix, "    ")));
        }
    }
    lines.join("\n")
}
