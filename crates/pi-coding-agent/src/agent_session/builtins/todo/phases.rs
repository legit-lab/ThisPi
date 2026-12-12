use super::actions::{Change, position_index};
use super::format::sanitize;
use super::params::Params;
use super::{Phase, PhaseStatus, TodoState};

impl TodoState {
    fn phase_index(&self, phase: Option<u64>, action: &str) -> Result<usize, String> {
        let id = phase.ok_or_else(|| format!("phase required for {action}"))?;
        self.phases.iter().position(|phase| phase.id == id).ok_or_else(|| format!("phase: P{id} not found"))
    }

    pub(super) fn add_phase(&mut self, params: Params) -> Result<Change, String> {
        let title = nonblank(params.title).ok_or("title required for add_phase")?;
        let id = self.next_phase_id;
        let text = format!("Added phase P{id}: {} (pending)", sanitize(&title));
        self.next_phase_id = id.checked_add(1).ok_or("Phase id limit reached")?;
        let index =
            params.position.map_or(self.phases.len(), |position| position_index(position, self.phases.len() + 1));
        self.phases.insert(index, Phase { id, title, goal: nonblank(params.goal), status: PhaseStatus::Pending });
        Ok(Change::Write(text))
    }

    pub(super) fn update_phase(&mut self, params: Params) -> Result<Change, String> {
        let index = self.phase_index(params.phase, "update_phase")?;
        if params.title.is_none() && params.goal.is_none() && params.status.is_none() && params.position.is_none() {
            return Err("update_phase requires at least one of: title, goal, status, position".into());
        }
        let phase = &self.phases[index];
        let (id, from) = (phase.id, phase.status);
        let to = params.status.as_deref().map_or(Ok(from), parse_status)?;
        let target = params.position.map_or(index, |position| position_index(position, self.phases.len()));
        let mut updated = phase.clone();
        updated.status = to;
        if let Some(title) = nonblank(params.title) {
            updated.title = title;
        }
        if params.goal.is_some() {
            updated.goal = nonblank(params.goal);
        }
        if index == target && updated == *phase {
            return Ok(Change::Read(format!(
                "No change: phase P{id} already matches the requested values (status: {})",
                to.as_str()
            )));
        }
        self.phases.remove(index);
        self.phases.insert(target, updated);
        let text = if from == to {
            format!("Updated phase P{id}")
        } else {
            format!("Updated phase P{id} ({} → {})", from.as_str(), to.as_str())
        };
        Ok(Change::Write(text))
    }

    pub(super) fn set_goal(&mut self, params: Params) -> Result<Change, String> {
        let index = self.phase_index(params.phase, "set_goal")?;
        let phase = &mut self.phases[index];
        let goal = nonblank(params.goal);
        let id = phase.id;
        let text = goal.as_deref().map_or_else(
            || format!("Cleared goal of phase P{id}"),
            |goal| format!("Set goal of phase P{id}: {}", sanitize(goal)),
        );
        if phase.goal == goal {
            return Ok(Change::Read(text));
        }
        phase.goal = goal;
        Ok(Change::Write(text))
    }

    pub(super) fn delete_phase(&mut self, params: Params) -> Result<Change, String> {
        let index = self.phase_index(params.phase, "delete_phase")?;
        let phase = self.phases.remove(index);
        let mut moved = 0;
        for task in self.tasks.iter_mut().filter(|task| task.phase == Some(phase.id)) {
            task.phase = None;
            moved += 1;
        }
        Ok(Change::Write(format!(
            "Deleted phase P{}: {} ({moved} tasks moved to no phase)",
            phase.id,
            sanitize(&phase.title)
        )))
    }
}

fn nonblank(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty())
}

fn parse_status(text: &str) -> Result<PhaseStatus, String> {
    match text {
        "pending" => Ok(PhaseStatus::Pending),
        "in_progress" => Ok(PhaseStatus::InProgress),
        "completed" => Ok(PhaseStatus::Completed),
        _ => Err(format!("invalid phase status \"{text}\"")),
    }
}
