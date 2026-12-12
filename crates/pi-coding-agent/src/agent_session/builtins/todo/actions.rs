use std::collections::HashSet;

use serde_json::Value;

use super::format::{self, sanitize};
use super::params::{self, Action, Params};
use super::{PhaseStatus, TodoItem, TodoState, TodoStatus};

pub(super) enum Change {
    Read(String),
    Write(String),
}

impl TodoState {
    pub(super) fn apply(&mut self, action: Action, params: Params) -> Result<Change, String> {
        match action {
            Action::Create => self.create(params),
            Action::Update => self.update(params),
            Action::List => {
                let status = params.status.as_deref().map(parse_status).transpose()?;
                let tasks = self.tasks.iter().filter(|task| {
                    (params.include_deleted || task.status != TodoStatus::Deleted)
                        && status.is_none_or(|status| task.status == status)
                });
                Ok(Change::Read(format::list(self, tasks)))
            }
            Action::Get => {
                let index = self.task_index(params.id, "get")?;
                Ok(Change::Read(format::get(self, &self.tasks[index])))
            }
            Action::Delete => self.delete(params),
            Action::Clear => {
                let count = self.tasks.len();
                *self = Self::default();
                Ok(Change::Write(format!("Cleared {count} tasks")))
            }
            Action::Move => self.move_task(params),
            Action::AddPhase => self.add_phase(params),
            Action::UpdatePhase => self.update_phase(params),
            Action::SetGoal => self.set_goal(params),
            Action::DeletePhase => self.delete_phase(params),
        }
    }

    fn task_index(&self, id: Option<u64>, action: &str) -> Result<usize, String> {
        let id = id.ok_or_else(|| format!("id required for {action}"))?;
        self.tasks.iter().position(|task| task.id == id).ok_or_else(|| format!("#{id} not found"))
    }

    fn checked_phase(&self, phase: Option<u64>) -> Result<Option<u64>, String> {
        match phase {
            None | Some(0) => Ok(None),
            Some(id) if self.phase(id).is_some() => Ok(Some(id)),
            Some(id) => Err(format!("phase: P{id} not found")),
        }
    }

    fn check_dependency(&self, id: u64, field: &str) -> Result<(), String> {
        match self.tasks.iter().find(|task| task.id == id) {
            Some(task) if task.status != TodoStatus::Deleted => Ok(()),
            Some(_) => Err(format!("{field}: #{id} is deleted")),
            None => Err(format!("{field}: #{id} not found")),
        }
    }

    fn create(&mut self, mut params: Params) -> Result<Change, String> {
        let batch = params.tasks.take();
        let is_batch = batch.is_some();
        let items = match batch {
            Some(batch) => self.batch_specs(&params, &batch)?,
            None => vec![params],
        };
        let next_id = self.next_id.checked_add(items.len() as u64).ok_or("Task id limit reached")?;
        let mut new = Vec::with_capacity(items.len());
        for (id, params) in (self.next_id..next_id).zip(items) {
            let text = params.subject.filter(|text| !text.trim().is_empty()).ok_or("subject required for create")?;
            let blocked_by = params.blocked_by.unwrap_or_default();
            for dep in &blocked_by {
                if is_batch && (self.next_id..next_id).contains(dep) {
                    return Err(format!(
                        "blockedBy: #{dep} is another item in this batch; create the prerequisite first, then the dependent with blockedBy"
                    ));
                }
                self.check_dependency(*dep, "blockedBy")?;
            }
            let phase = self.checked_phase(params.phase)?;
            new.push(TodoItem {
                id,
                text,
                description: params.description.filter(|text| !text.is_empty()),
                active_form: params.active_form.filter(|text| !text.is_empty()),
                status: TodoStatus::Pending,
                blocked_by,
                owner: params.owner.filter(|text| !text.is_empty()),
                metadata: params.metadata,
                phase,
            });
        }
        let text = new
            .iter()
            .map(|task| format!("Created #{}: {} (pending)", task.id, sanitize(&task.text)))
            .collect::<Vec<_>>()
            .join("\n");
        self.tasks.extend(new);
        self.next_id = next_id;
        Ok(Change::Write(text))
    }

    fn batch_specs(&self, params: &Params, batch: &[Value]) -> Result<Vec<Params>, String> {
        if params.subject.is_some() {
            return Err("create requires subject or tasks[], not both".into());
        }
        let fields: Vec<_> = [
            ("description", params.description.is_some()),
            ("activeForm", params.active_form.is_some()),
            ("blockedBy", params.blocked_by.is_some()),
            ("owner", params.owner.is_some()),
            ("metadata", params.metadata.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, present)| present.then_some(name))
        .collect();
        if !fields.is_empty() {
            return Err(format!("create with tasks[] takes {} on each item, not at the top level", fields.join(", ")));
        }
        if batch.is_empty() {
            return Err("tasks[] must be non-empty".into());
        }
        self.checked_phase(params.phase)?;
        batch
            .iter()
            .enumerate()
            .map(|(index, raw)| {
                let mut item = params::parse(raw).map_err(|error| format!("tasks[{index}]: {error}"))?;
                if item.subject.as_ref().is_none_or(|text| text.trim().is_empty()) {
                    return Err(format!("tasks[{index}]: subject required for create"));
                }
                item.phase = item.phase.or(params.phase);
                self.checked_phase(item.phase).map_err(|error| format!("tasks[{index}]: {error}"))?;
                Ok(item)
            })
            .collect()
    }

    fn update(&mut self, params: Params) -> Result<Change, String> {
        let index = self.task_index(params.id, "update")?;
        let current = &self.tasks[index];
        let (id, from) = (current.id, current.status);
        let mut updated = current.clone();
        if !has_mutation(&params) {
            return Err("update requires at least one mutable field: subject, description, activeForm, status, owner, metadata, addBlockedBy, or removeBlockedBy".into());
        }
        if let Some(raw) = params.status {
            let to = parse_status(&raw)?;
            if !from.can_become(to) {
                return Err(format!("illegal transition {} → {}", from.as_str(), to.as_str()));
            }
            updated.status = to;
        }
        if let Some(remove) = params.remove_blocked_by {
            updated.blocked_by.retain(|dep| !remove.contains(dep));
        }
        if let Some(add) = params.add_blocked_by.filter(|deps| !deps.is_empty()) {
            self.add_dependencies(&mut updated, add)?;
        }
        if params.phase.is_some() {
            updated.phase = self.checked_phase(params.phase)?;
        }
        if let Some(patch) = params.metadata {
            let mut metadata = updated.metadata.take().unwrap_or_default();
            for (key, value) in patch {
                if value.is_null() {
                    metadata.remove(&key);
                } else {
                    metadata.insert(key, value);
                }
            }
            updated.metadata = (!metadata.is_empty()).then_some(metadata);
        }
        if let Some(subject) = params.subject {
            updated.text = subject;
        }
        for (field, value) in [
            (&mut updated.description, params.description),
            (&mut updated.active_form, params.active_form),
            (&mut updated.owner, params.owner),
        ] {
            if value.is_some() {
                *field = value;
            }
        }
        let changed = updated != *current;
        let to = updated.status;
        let phase_started =
            to == TodoStatus::InProgress && updated.phase.is_some_and(|id| self.start_pending_phase(id));
        if !changed && !phase_started {
            return Ok(Change::Read(format!(
                "No change: #{id} already matches the requested values (status: {})",
                to.as_str()
            )));
        }
        self.tasks[index] = updated;
        let text = if from == to {
            format!("Updated #{id}")
        } else {
            format!("Updated #{id} ({} → {})", from.as_str(), to.as_str())
        };
        Ok(Change::Write(text))
    }

    fn add_dependencies(&self, task: &mut TodoItem, dependencies: Vec<u64>) -> Result<(), String> {
        for dep in dependencies {
            if dep == task.id {
                return Err(format!("cannot block #{} on itself", task.id));
            }
            self.check_dependency(dep, "addBlockedBy")?;
            if !task.blocked_by.contains(&dep) {
                task.blocked_by.push(dep);
            }
        }
        let mut remaining = task.blocked_by.clone();
        let mut visited = HashSet::new();
        while let Some(id) = remaining.pop() {
            if id == task.id {
                return Err("addBlockedBy would create a cycle in the blockedBy graph".into());
            }
            if visited.insert(id)
                && let Some(prerequisite) = self.tasks.iter().find(|item| item.id == id)
            {
                remaining.extend(prerequisite.blocked_by.iter().copied());
            }
        }
        Ok(())
    }

    fn start_pending_phase(&mut self, id: u64) -> bool {
        if let Some(phase) = self.phases.iter_mut().find(|phase| phase.id == id)
            && phase.status == PhaseStatus::Pending
        {
            phase.status = PhaseStatus::InProgress;
            return true;
        }
        false
    }

    fn delete(&mut self, params: Params) -> Result<Change, String> {
        let index = self.task_index(params.id, "delete")?;
        let task = &mut self.tasks[index];
        if task.status == TodoStatus::Deleted {
            return Err(format!("#{} is already deleted", task.id));
        }
        task.status = TodoStatus::Deleted;
        Ok(Change::Write(format!("Deleted #{}: {}", task.id, sanitize(&task.text))))
    }

    fn move_task(&mut self, params: Params) -> Result<Change, String> {
        let index = self.task_index(params.id, "move")?;
        let id = self.tasks[index].id;
        let position = params.position.filter(|pos| *pos > 0).ok_or("position required for move (1-based)")?;
        let target = position_index(position, self.tasks.len());
        if index == target {
            return Ok(Change::Read(format!("No change: #{id} is already at that position")));
        }
        let task = self.tasks.remove(index);
        self.tasks.insert(target, task);
        Ok(Change::Write(format!("Moved #{id} to position {}", target + 1)))
    }
}

fn parse_status(text: &str) -> Result<TodoStatus, String> {
    match text {
        "pending" => Ok(TodoStatus::Pending),
        "in_progress" => Ok(TodoStatus::InProgress),
        "completed" => Ok(TodoStatus::Completed),
        "deleted" => Ok(TodoStatus::Deleted),
        _ => Err(format!("invalid status \"{text}\"")),
    }
}

fn has_mutation(params: &Params) -> bool {
    let nonempty = |ids: &Option<Vec<u64>>| ids.as_ref().is_some_and(|ids| !ids.is_empty());
    params.subject.is_some()
        || params.description.is_some()
        || params.active_form.is_some()
        || params.status.is_some()
        || params.owner.is_some()
        || params.metadata.is_some()
        || params.phase.is_some()
        || nonempty(&params.add_blocked_by)
        || nonempty(&params.remove_blocked_by)
}

pub(super) fn position_index(position: u64, len: usize) -> usize {
    usize::try_from(position.saturating_sub(1)).map_or(len - 1, |index| index.min(len - 1))
}
