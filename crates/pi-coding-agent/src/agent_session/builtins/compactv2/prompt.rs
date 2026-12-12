//! OpenCode v2 structured compaction prompt, template verification, and single-retry nudge.

const SUMMARY_TEMPLATE: &str = r#"You MUST use this format for your response (you may omit sections that aren't applicable). Do not include the <template> tags in your response.
<template>
## Objective
- [one or two brief sentences describing what the user is trying to accomplish]

## Requirements
- [constraints, preferences, requirements, and scope boundaries stated by the user, or "(none)"]

## Decisions
- [decisions already made and why, or "(none)"]

## Work State
Break the objective into smaller goals and report which are completed, which are being worked on, and which are blocked.
### Completed
- [goals that have been completed; otherwise "(none)"]

### Active
- [goals currently being worked on; otherwise "(none)"]

### Blocked
- [anything blocking progress, and why; otherwise "(none)"]

## Next Move
1. [ordered list of next actions, or "(none)"]

## Relevant Files
List the files and directories, other than the current working directory, that another agent would need to open to continue this work. Include at most 15, most important first. Do not list every file that was read or changed. Include paths outside the current working directory when relevant. If none, write "(none)".
- `[file or directory path]`: [brief reason it matters]

## Important Context
- [facts the next agent cannot continue without and cannot easily find on its own; or "(none)"]
</template>"#;

const SUMMARY_RULES: &str = r#"Rules:
- Keep each section concise. Use terse, single-line bullets, not prose paragraphs or nested lists.
- Prefer short references over detailed restatement. It is fine to leave out information the next agent can recover from the code or the files listed above.
- Preserve exact file paths, symbols, commands, error strings, URLs, and identifiers.
- Carry forward only user questions or requests that remain unanswered or require further action. Do not repeat ones that newer history has answered or resolved. Preserve exact wording when carrying one forward.
- Preserve consequential workflow state, including whether changes are uncommitted, committed, pushed, under review, or merged.
- Do not mention the summary process or that context was compacted."#;

pub(super) const NUDGE_PROMPT: &str = "The previous response did not fill in the required summary template. Do not call tools. Return the summary as text using the exact section headings from the template.";

const LEGACY_PI_HEADINGS: &[&str] = &["## Goal", "## Constraints & Preferences", "## Additional Context"];

const TEMPLATE_HEADINGS: &[&str] = &[
    "## Objective",
    "## Requirements",
    "## Decisions",
    "## Work State",
    "## Next Move",
    "## Relevant Files",
    "## Important Context",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptMode {
    Initial,
    Update,
    UpdateFromLegacy,
}

impl PromptMode {
    pub fn from_previous(previous_summary: Option<&str>) -> Self {
        let Some(prev) = previous_summary else {
            return Self::Initial;
        };
        if LEGACY_PI_HEADINGS.iter().any(|heading| prev.contains(heading)) {
            Self::UpdateFromLegacy
        } else {
            Self::Update
        }
    }
}

/// Build the OpenCode v2 compaction prompt appended as a single user turn to preserve prompt cache.
pub(super) fn build_prompt(mode: PromptMode, custom_instructions: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(8);
    match mode {
        PromptMode::Initial => {
            parts.push(
                "You MUST summarize the conversation above into a structured summary that will be given to another agent to resume the work.".into(),
            );
        }
        PromptMode::Update | PromptMode::UpdateFromLegacy => {
            parts
                .push("Update the existing checkpoint in the conversation above into one consolidated summary.".into());
            if mode == PromptMode::UpdateFromLegacy {
                parts.push(
                    "The existing checkpoint was written with an earlier format. Rewrite it cleanly into the new sections below while preserving all user requirements, decisions, exact paths, and open questions.".into(),
                );
            }
            parts.push(
                "Newer history always takes precedence over the existing checkpoint. Preserve previous information unless newer history clearly contradicts, supersedes, resolves, or makes it stale. If something is no longer relevant to continuing the work, you may remove it.".into(),
            );
            parts.push(
                "Incorporate newer requirements, decisions, progress, and context. Reconcile Work State and Next Move: move completed work out of Active, remove resolved blockers and answered questions, and preserve unresolved or pending work.".into(),
            );
            parts.push(
                "Return only the updated Markdown sections. Do not reproduce any wrapper tags from the previous checkpoint.".into(),
            );
        }
    }

    parts.push(
        "Summarize only what the user and the assistant said and did. Leave out instructions and setup the assistant was given rather than told by the user: repository conventions, instruction files such as AGENTS.md, and environment details like the session ID. The next agent receives current versions of all of these separately.".into(),
    );
    parts.push(SUMMARY_TEMPLATE.into());
    parts.push(SUMMARY_RULES.into());
    if let Some(focus) = custom_instructions.map(str::trim).filter(|text| !text.is_empty()) {
        parts.push(format!("Additional focus requested by the user:\n{focus}"));
    }
    parts.push("Do not continue the task or call tools.".into());
    parts.push(
        "Return only the structured summary in the requested format. Do not include a preamble, explanation, or other commentary.".into(),
    );
    parts.join("\n\n")
}

/// Whether `text` includes at least one required OpenCode v2 template section heading.
pub(super) fn matches_template(text: &str) -> bool {
    text.lines().any(|line| TEMPLATE_HEADINGS.contains(&line.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_initial_and_update_prompts_with_custom_focus() {
        let initial = build_prompt(PromptMode::Initial, Some("keep SQL migration details"));
        assert!(initial.contains("## Objective"));
        assert!(initial.contains("## Work State"));
        assert!(initial.contains("keep SQL migration details"));
        assert!(initial.contains("Do not continue the task or call tools."));

        assert_eq!(PromptMode::from_previous(None), PromptMode::Initial);
        assert_eq!(PromptMode::from_previous(Some("## Objective\n- x")), PromptMode::Update);
        assert_eq!(PromptMode::from_previous(Some("## Goal\n- x")), PromptMode::UpdateFromLegacy);

        let update = build_prompt(PromptMode::UpdateFromLegacy, None);
        assert!(update.contains("Update the existing checkpoint"));
        assert!(update.contains("earlier format"));
    }

    #[test]
    fn validates_template_headings() {
        assert!(matches_template("## Objective\n- Fix build\n## Next Move\n1. Run tests"));
        assert!(!matches_template("Sure, here is a summary without headings."));
    }
}
