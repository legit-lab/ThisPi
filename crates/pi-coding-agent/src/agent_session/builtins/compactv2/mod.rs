//! Native `builtin:compactv2`: OpenCode v2 style fast, prompt-cache-preserving compaction with
//! template verification, progressive overflow flattening, background precomputation, and full
//! settings configurability. Produces standard Pi `compaction` session entries.

mod engine;
mod flatten;
mod precompute;
mod prompt;

use std::sync::Arc;

use pi_ai::{AssistantMessage, Model};
use serde_json::json;
use tokio_util::sync::CancellationToken;

pub(crate) use self::precompute::CompactV2Runtime;

use self::engine::{
    PrefixSnapshot, RunInput, calculate_ceiling, effective_prepare_settings, estimate_kept_tokens,
    resolve_compact_v2_model, run_compaction_v2,
};
use self::precompute::{
    CACHE_LIFETIME_MS, CACHE_MARGIN_MS, PRECOMPUTED_TAIL_SHARE, PrecomputedEntry, PrecomputedOutcome, branch_first_id,
};
use super::super::compaction::{BeforeCompact, CompactFailedFlags, no_model_selected_message};
use super::super::{AgentSession, AgentSessionEvent, CompactionReason, SummarizationSource, lock};
use crate::compaction::{
    CompactionResult, CompactionSettings, calculate_context_tokens, estimate_projected_context_tokens,
    prepare_compaction, prepare_compaction_entries,
};
use crate::session::{NewCompaction, context};
use crate::settings::{CompactV2Thinking, CompactV2Toggle};

/// Whether auto-compaction will retry the failed assistant response after compacting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactV2RetryMode {
    Normal,
    RetryAfterOverflow,
}

impl CompactV2RetryMode {
    pub(crate) fn will_retry(self) -> bool {
        matches!(self, Self::RetryAfterOverflow)
    }
}

/// Parsed `/compactv2 ...` command intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactV2SlashCommand {
    Run(Option<String>),
    Status,
    Help,
    SetAuto(bool),
    SetBackground(bool),
    SetThinking(String),
    SetKeep(String),
    SetReserve(String),
    SetLead(String),
    SetModel(String),
    Reset,
    Invalid(String),
}

/// Parse `/compactv2 ...` into a structured command, or `None` if not `/compactv2`.
pub fn parse_compact_v2_slash(text: &str) -> Option<CompactV2SlashCommand> {
    let rest = text.trim().strip_prefix("/compactv2")?;
    if rest.is_empty() {
        return Some(CompactV2SlashCommand::Run(None));
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let arg = rest.trim();
    if arg.is_empty() {
        return Some(CompactV2SlashCommand::Run(None));
    }
    if arg == "status" {
        return Some(CompactV2SlashCommand::Status);
    }
    if arg == "help" || arg == "--help" || arg == "-h" {
        return Some(CompactV2SlashCommand::Help);
    }
    if arg == "reset" {
        return Some(CompactV2SlashCommand::Reset);
    }
    let mut parts = arg.split_whitespace();
    let head = parts.next().unwrap_or_default();
    let tail = arg.strip_prefix(head).map(str::trim).unwrap_or_default();
    let single_arg = !tail.is_empty() && !tail.contains(char::is_whitespace);
    match head {
        "auto" if tail.is_empty() || single_arg => parse_on_off(tail)
            .map(CompactV2SlashCommand::SetAuto)
            .or_else(|| Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 auto on|off".into()))),
        "background" | "bg" | "precompute" if tail.is_empty() || single_arg => parse_on_off(tail)
            .map(CompactV2SlashCommand::SetBackground)
            .or_else(|| Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 background on|off".into()))),
        "thinking" if tail.is_empty() || single_arg => {
            if tail.is_empty() {
                Some(CompactV2SlashCommand::Invalid(
                    "Usage: /compactv2 thinking <off|minimal|low|medium|high|xhigh|inherit>".into(),
                ))
            } else {
                Some(CompactV2SlashCommand::SetThinking(tail.to_owned()))
            }
        }
        "keep" if tail.is_empty() || single_arg => {
            if tail.is_empty() {
                Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 keep <tokens> (e.g. 15000)".into()))
            } else {
                Some(CompactV2SlashCommand::SetKeep(tail.to_owned()))
            }
        }
        "reserve" if tail.is_empty() || single_arg => {
            if tail.is_empty() {
                Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 reserve <tokens|auto>".into()))
            } else {
                Some(CompactV2SlashCommand::SetReserve(tail.to_owned()))
            }
        }
        "lead" if tail.is_empty() || single_arg => {
            if tail.is_empty() {
                Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 lead <tokens> (e.g. 60000)".into()))
            } else {
                Some(CompactV2SlashCommand::SetLead(tail.to_owned()))
            }
        }
        "model" if tail.is_empty() || single_arg => {
            if tail.is_empty() {
                Some(CompactV2SlashCommand::Invalid("Usage: /compactv2 model <provider/id|inherit>".into()))
            } else {
                Some(CompactV2SlashCommand::SetModel(tail.to_owned()))
            }
        }
        _ => Some(CompactV2SlashCommand::Run(Some(arg.to_owned()))),
    }
}

fn parse_on_off(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => Some(true),
        "off" | "false" | "0" | "disable" | "disabled" => Some(false),
        _ => None,
    }
}

impl AgentSession {
    fn compact_v2_runtime(&self) -> Arc<CompactV2Runtime> {
        let mut builtins = lock(&self.builtins);
        Arc::clone(builtins.compact_v2.get_or_insert_with(|| Arc::new(CompactV2Runtime::new())))
    }

    /// Whether automatic threshold/overflow compaction should be handled by `builtin:compactv2`.
    pub fn should_use_compact_v2_auto(&self) -> bool {
        self.builtin_extension_enabled("compactv2") && self.settings().compact_v2_settings().auto
    }

    /// Human-readable status and active configuration for `/compactv2 status`.
    pub fn compact_v2_status_text(&self) -> String {
        if !self.builtin_extension_enabled("compactv2") {
            return "CompactV2 built-in extension is disabled (`pi extensions enable builtin:compactv2`).".into();
        }
        let cfg = self.settings().compact_v2_settings();
        let reserve = cfg.reserve_tokens.map_or_else(|| "auto (max 15% / 16000)".to_owned(), |v| format!("{v} tokens"));
        let model = cfg.model.as_deref().unwrap_or("inherit (active model, warm cache)");
        let precompute = match self.compact_v2_runtime().has_ready_or_pending() {
            Some((state, keep_id)) => format!("{state} (anchor {keep_id})"),
            None => "idle".to_owned(),
        };
        [
            "CompactV2 (builtin:compactv2 — OpenCode v2 cache-preserving engine)".to_owned(),
            format!("  auto:       {} (replaces native auto-compaction when on)", if cfg.auto { "on" } else { "off" }),
            format!(
                "  background: {} (lead {} tokens, state: {precompute})",
                if cfg.background { "on" } else { "off" },
                cfg.precompute_lead_tokens
            ),
            format!("  thinking:   {}", cfg.thinking.as_str()),
            format!("  keep:       {} recent tokens", cfg.keep_recent_tokens),
            format!("  reserve:    {reserve}"),
            format!("  model:      {model}"),
            "Use `/compactv2 help` for commands, or `/compactv2 [focus instructions]` to compact now.".to_owned(),
        ]
        .join("\n")
    }

    /// Apply a non-execution `/compactv2` subcommand (`status`, `help`, settings changes) and return
    /// the text to display, or `None` when the command should run compaction (`Run`).
    pub fn apply_compact_v2_command(&self, cmd: &CompactV2SlashCommand) -> Option<String> {
        if !self.builtin_extension_enabled("compactv2") {
            return Some("CompactV2 built-in extension is disabled (`pi extensions enable builtin:compactv2`).".into());
        }
        match cmd {
            CompactV2SlashCommand::Run(_) => None,
            CompactV2SlashCommand::Status => Some(self.compact_v2_status_text()),
            CompactV2SlashCommand::Help => Some(
                [
                    "CompactV2 commands:",
                    "  /compactv2 [instructions]             Compact now using cache-preserving v2 engine",
                    "  /compactv2 status                     Show active CompactV2 settings & precompute state",
                    "  /compactv2 auto on|off                Use CompactV2 for automatic threshold/overflow compaction",
                    "  /compactv2 background on|off          Toggle background precompute while prompt cache is warm",
                    "  /compactv2 thinking <level>           off|minimal|low|medium|high|xhigh|inherit (default: low)",
                    "  /compactv2 keep <tokens>              Recent tokens kept verbatim (default: 15000)",
                    "  /compactv2 reserve <tokens|auto>      Reserve headroom override or auto (15% / min 16000)",
                    "  /compactv2 lead <tokens>              Precompute lead before ceiling (default: 60000)",
                    "  /compactv2 model <provider/id|inherit> Summary model override or inherit active model",
                    "  /compactv2 reset                      Restore default CompactV2 settings",
                ]
                .join("\n"),
            ),
            CompactV2SlashCommand::SetAuto(enabled) => {
                let toggle = if *enabled { CompactV2Toggle::On } else { CompactV2Toggle::Off };
                self.settings().set_compact_v2_auto(toggle);
                if !enabled {
                    self.compact_v2_runtime().clear();
                }
                Some(if *enabled {
                    "CompactV2 auto-compaction enabled (replaces native auto-compaction for threshold/overflow).".into()
                } else {
                    "CompactV2 auto-compaction disabled (native Pi auto-compaction restored).".into()
                })
            }
            CompactV2SlashCommand::SetBackground(enabled) => {
                let toggle = if *enabled { CompactV2Toggle::On } else { CompactV2Toggle::Off };
                self.settings().set_compact_v2_background(toggle);
                if !enabled {
                    self.compact_v2_runtime().clear();
                }
                Some(format!("CompactV2 background precompute {}.", if *enabled { "enabled" } else { "disabled" }))
            }
            CompactV2SlashCommand::SetThinking(raw) => match CompactV2Thinking::parse(raw) {
                Some(level) => {
                    self.settings().set_compact_v2_thinking(level);
                    Some(format!("CompactV2 thinking level set to `{}`.", level.as_str()))
                }
                None => Some(format!(
                    "Invalid thinking level `{raw}`. Use: off, minimal, low, medium, high, xhigh, or inherit."
                )),
            },
            CompactV2SlashCommand::SetKeep(raw) => match raw.parse::<u64>() {
                Ok(tokens) if tokens <= 500_000 => {
                    self.settings().set_compact_v2_keep_recent_tokens(tokens);
                    self.compact_v2_runtime().clear();
                    Some(format!("CompactV2 keepRecentTokens set to {tokens}."))
                }
                _ => Some(format!("Invalid token count `{raw}`. Use an integer between 0 and 500000.")),
            },
            CompactV2SlashCommand::SetReserve(raw) => {
                if raw.eq_ignore_ascii_case("auto") || raw.eq_ignore_ascii_case("default") {
                    self.settings().set_compact_v2_reserve_tokens(None);
                    Some("CompactV2 reserveTokens reset to auto (max 15% of window or 16000).".into())
                } else if let Ok(tokens) = raw.parse::<u64>()
                    && tokens >= 1_024
                {
                    self.settings().set_compact_v2_reserve_tokens(Some(tokens));
                    Some(format!("CompactV2 reserveTokens set to {tokens}."))
                } else {
                    Some(format!("Invalid reserve `{raw}`. Use `auto` or an integer >= 1024."))
                }
            }
            CompactV2SlashCommand::SetLead(raw) => match raw.parse::<u64>() {
                Ok(tokens) if tokens >= 4_000 => {
                    self.settings().set_compact_v2_precompute_lead_tokens(tokens);
                    Some(format!("CompactV2 precomputeLeadTokens set to {tokens}."))
                }
                _ => Some(format!("Invalid lead `{raw}`. Use an integer >= 4000.")),
            },
            CompactV2SlashCommand::SetModel(raw) => {
                if raw.eq_ignore_ascii_case("inherit")
                    || raw.eq_ignore_ascii_case("default")
                    || raw.eq_ignore_ascii_case("none")
                {
                    self.settings().set_compact_v2_model(None);
                    self.compact_v2_runtime().clear();
                    Some("CompactV2 model set to `inherit` (active model with warm prompt cache).".into())
                } else {
                    let fallback = self.model().unwrap_or_default();
                    match resolve_compact_v2_model(self, Some(raw), &fallback) {
                        Ok(model) => {
                            let id = format!("{}/{}", model.provider, model.id);
                            self.settings().set_compact_v2_model(Some(&id));
                            self.compact_v2_runtime().clear();
                            Some(format!("CompactV2 model set to `{id}`."))
                        }
                        Err(err) => Some(err.to_string()),
                    }
                }
            }
            CompactV2SlashCommand::Reset => {
                self.settings().reset_compact_v2_settings();
                self.compact_v2_runtime().clear();
                Some("CompactV2 settings reset to defaults (auto=off, background=on, thinking=low, keep=15000).".into())
            }
            CompactV2SlashCommand::Invalid(msg) => Some(msg.to_owned()),
        }
    }

    /// Manually run `builtin:compactv2` (`/compactv2 [instructions]`).
    pub async fn compact_v2(&self, custom_instructions: Option<&str>) -> anyhow::Result<CompactionResult> {
        if !self.builtin_extension_enabled("compactv2") {
            anyhow::bail!("CompactV2 built-in extension is disabled.");
        }
        self.abort().await;
        let cancel = CancellationToken::new();
        let child_cancel = cancel.child_token();
        lock(&self.state).manual_compaction = Some(cancel);
        self.notify_idle();
        self.emit(&AgentSessionEvent::CompactionStart { reason: CompactionReason::Manual });
        lock(&self.state).compaction_cancelled_by_extension = false;
        let mut from_extension = false;
        let result = self
            .run_compact_v2_flow(
                custom_instructions,
                &child_cancel,
                (CompactionReason::Manual, CompactV2RetryMode::Normal),
                &mut from_extension,
            )
            .await;
        lock(&self.state).manual_compaction = None;
        self.notify_idle();
        let (result, aborted, error_message) = match result {
            Ok(result) => (Ok(result), false, None),
            Err(error) => {
                let aborted = child_cancel.is_cancelled() || lock(&self.state).compaction_cancelled_by_extension;
                let message = (!aborted).then(|| format!("CompactV2 failed: {error}"));
                (Err(error), aborted, message)
            }
        };
        self.emit(&AgentSessionEvent::CompactionEnd {
            reason: CompactionReason::Manual,
            result: result.as_ref().ok(),
            aborted,
            will_retry: false,
            error_message: error_message.as_deref().map(str::to_owned),
        });
        if result.is_err() {
            self.emit_compact_failed(
                CompactionReason::Manual,
                error_message.as_deref(),
                CompactFailedFlags { aborted, will_retry: false, from_extension },
            )
            .await;
        }
        result
    }

    /// Automatic threshold or overflow compaction routed through `builtin:compactv2`.
    pub(crate) async fn run_auto_compaction_v2(
        &self,
        reason: CompactionReason,
        retry_mode: CompactV2RetryMode,
    ) -> bool {
        let will_retry = retry_mode.will_retry();
        let cancel = CancellationToken::new();
        let child_cancel = cancel.child_token();
        lock(&self.state).auto_compaction = Some(cancel);
        self.notify_idle();
        self.emit(&AgentSessionEvent::CompactionStart { reason });
        lock(&self.state).compaction_cancelled_by_extension = false;
        let mut from_extension = false;
        let result = self.run_compact_v2_flow(None, &child_cancel, (reason, retry_mode), &mut from_extension).await;
        lock(&self.state).auto_compaction = None;
        self.notify_idle();
        match result {
            Ok(result) => {
                self.emit(&AgentSessionEvent::CompactionEnd {
                    reason,
                    result: Some(&result),
                    aborted: false,
                    will_retry,
                    error_message: None,
                });
                will_retry || self.agent.has_queued_messages()
            }
            Err(error) => {
                let aborted = child_cancel.is_cancelled() || lock(&self.state).compaction_cancelled_by_extension;
                let error_message = (!aborted).then(|| match reason {
                    CompactionReason::Overflow => format!("CompactV2 overflow recovery failed: {error}"),
                    _ => format!("CompactV2 auto-compaction failed: {error}"),
                });
                self.emit(&AgentSessionEvent::CompactionEnd {
                    reason,
                    result: None,
                    aborted,
                    will_retry: false,
                    error_message: error_message.as_deref().map(str::to_owned),
                });
                self.emit_compact_failed(
                    reason,
                    error_message.as_deref(),
                    CompactFailedFlags { aborted, will_retry: false, from_extension },
                )
                .await;
                false
            }
        }
    }

    async fn run_compact_v2_flow(
        &self,
        instructions: Option<&str>,
        cancel: &CancellationToken,
        (reason, retry_mode): (CompactionReason, CompactV2RetryMode),
        from_extension: &mut bool,
    ) -> anyhow::Result<CompactionResult> {
        let active_model = self.model().ok_or_else(|| anyhow::anyhow!(no_model_selected_message()))?;
        let cfg = self.settings().compact_v2_settings();
        let (base_model, session_thinking) = self.summary_model(&active_model, cancel).await?;
        let summary_model = resolve_compact_v2_model(self, cfg.model.as_deref(), &base_model)?;
        let thinking = cfg.thinking.resolve(session_thinking);
        let prep_settings = effective_prepare_settings(&summary_model, &cfg);
        let ceiling = calculate_ceiling(summary_model.context_window, cfg.reserve_tokens);
        let model_key = format!("{}/{}", summary_model.provider, summary_model.id);

        let (preparation, first_id, branch_owned) = {
            let session = self.session_manager();
            let branch = session.get_branch(None);
            let first = branch_first_id(&branch);
            let prep = match prepare_compaction(&session, &prep_settings) {
                Some(prep) => prep,
                None if session.leaf_entry().is_some_and(|e| e.compaction().is_some()) => {
                    anyhow::bail!("Already compacted")
                }
                None => anyhow::bail!("Nothing to compact (session too small)"),
            };
            let owned = branch.into_iter().cloned().collect::<Vec<_>>();
            (prep, first, owned)
        };

        let hooked = self.emit_before_compact(&preparation, instructions, reason, retry_mode, cancel).await?;
        *from_extension = matches!(hooked, BeforeCompact::Supplied(_));

        let mut result = match hooked {
            BeforeCompact::Supplied(supplied) => {
                self.compact_v2_runtime().clear();
                *supplied
            }
            BeforeCompact::Summarize(replaced) => {
                let effective_instructions = replaced.as_deref().or(instructions);
                let branch_refs: Vec<_> = branch_owned.iter().collect();
                let precomputed = if effective_instructions.is_none() && reason != CompactionReason::Overflow {
                    self.compact_v2_runtime().take_if_usable(&first_id, &model_key, &branch_refs, ceiling, cancel).await
                } else {
                    self.compact_v2_runtime().clear();
                    None
                };

                match precomputed {
                    Some(ready) => ready,
                    None => {
                        let prefix = PrefixSnapshot::capture(self, None);
                        let run_input = RunInput {
                            preparation: &preparation,
                            prefix,
                            model: &summary_model,
                            thinking_level: thinking,
                            custom_instructions: effective_instructions,
                            budget: ceiling,
                            overflow_trigger: reason == CompactionReason::Overflow,
                            stream_fn: Arc::clone(self.stream_fn()),
                            retry: self.retry_policy(),
                            on_retry: self.summarization_retry_callback(SummarizationSource::Compaction(reason)),
                            cancel: cancel.child_token(),
                            on_progress: None,
                        };
                        run_compaction_v2(run_input).await?
                    }
                }
            }
        };

        if cancel.is_cancelled() {
            anyhow::bail!("Compaction cancelled");
        }

        let entry = {
            let mut session = self.session_manager();
            let id = session.append_compaction_with(NewCompaction {
                summary: result.summary.to_owned(),
                first_kept_entry_id: Some(result.first_kept_entry_id.to_owned()),
                tokens_before: result.tokens_before,
                details: result.details.take(),
                from_hook: Some(*from_extension),
                usage: Some(result.usage),
            })?;
            result.details = session.get_entry(&id).and_then(|e| e.compaction()).and_then(|c| c.details.clone());
            let messages = session.build_session_projection().messages;
            result.estimated_tokens_after = Some(estimate_kept_tokens(&messages));
            session.get_entry(&id).map(|entry| serde_json::Value::Object(entry.raw().clone()))
        };
        self.compact_v2_runtime().clear();
        self.refresh_context();
        if let (Some(runner), Some(entry)) = (self.extension_runner(), entry) {
            let event = json!({
                "type": "session_compact",
                "compactionEntry": entry,
                "fromExtension": *from_extension,
                "reason": reason.as_str(),
                "willRetry": retry_mode.will_retry(),
            });
            runner.emit(event).await;
        }
        Ok(result)
    }

    /// Start an off-critical-path background summary when context nears the ceiling while the
    /// provider's prompt cache is still warm (mirrors OpenCode v2 `precompute`).
    pub(crate) fn maybe_precompute_compact_v2(&self, assistant: &AssistantMessage, anchor_entry_id: Option<&str>) {
        if !self.should_use_compact_v2_auto() {
            return;
        }
        let cfg = self.settings().compact_v2_settings();
        if !cfg.background {
            return;
        }
        let Some(active_model) = self.model() else { return };
        if active_model.api == pi_ai::providers::antigravity_acp::API {
            return;
        }
        let Ok(summary_model) = resolve_compact_v2_model(self, cfg.model.as_deref(), &active_model) else { return };
        let ceiling = calculate_ceiling(summary_model.context_window, cfg.reserve_tokens);
        let prep_settings = effective_prepare_settings(&summary_model, &cfg);
        let model_key = format!("{}/{}", summary_model.provider, summary_model.id);

        // Only precompute while the latest response's prompt cache is still warm.
        let age_ms = pi_ai::now_ms().saturating_sub(assistant.timestamp);
        if age_ms > CACHE_LIFETIME_MS - CACHE_MARGIN_MS {
            return;
        }

        let (first_id, keep_id, preparation, prefix_messages) = {
            let session = self.session_manager();
            let branch = session.get_branch(None);
            let Some(anchor_id) = anchor_entry_id.filter(|id| !id.is_empty()) else { return };
            let Some(anchor_pos) = branch.iter().position(|e| e.id() == anchor_id) else { return };
            if anchor_pos == 0 {
                return;
            }
            let projection = context::project_path(context::path_to_last(&branch));
            let estimated = estimate_projected_context_tokens(&projection, &branch).tokens;
            let measured = calculate_context_tokens(&assistant.usage);
            let current_tokens = measured.max(estimated);
            let lead = cfg.precompute_lead_tokens.min(ceiling / 2);
            if current_tokens < ceiling.saturating_sub(lead) {
                return;
            }
            let first = branch_first_id(&branch);
            if !self.compact_v2_runtime().should_start(&first, anchor_id, &model_key, &branch) {
                return;
            }
            let prior_entries = &branch[..anchor_pos];
            let Some(mut prep) = prepare_compaction_entries(prior_entries, &prep_settings) else { return };
            // Precompute summarizes everything strictly before `anchor_id`; `anchor_id` and anything
            // after it stay verbatim when swapped in.
            prep.first_kept_entry_id = anchor_id.to_owned();
            prep.tokens_before = current_tokens;
            let prior_projection = context::project_path(context::path_to_last(prior_entries));
            (first, anchor_id.to_owned(), prep, prior_projection.messages)
        };

        let prefix = PrefixSnapshot::capture(self, Some(prefix_messages));
        let thinking = cfg.thinking.resolve(self.thinking_level());
        let stream_fn = Arc::clone(self.stream_fn());
        let retry = self.retry_policy();
        let on_retry = self.summarization_retry_callback(SummarizationSource::Compaction(CompactionReason::Threshold));
        let cancel = CancellationToken::new();
        let task_cancel = cancel.child_token();
        let runtime = self.compact_v2_runtime();
        let task_runtime = Arc::clone(&runtime);
        let tail_limit = ((ceiling as f64) * PRECOMPUTED_TAIL_SHARE) as u64;
        let model_for_task: Model = summary_model;

        let handle = tokio::spawn(async move {
            let input = RunInput {
                preparation: &preparation,
                prefix,
                model: &model_for_task,
                thinking_level: thinking,
                custom_instructions: None,
                budget: ceiling,
                overflow_trigger: false,
                stream_fn,
                retry,
                on_retry,
                cancel: task_cancel,
                on_progress: None,
            };
            match run_compaction_v2(input).await {
                Ok(res) => Ok(PrecomputedOutcome {
                    summary: res.summary,
                    tokens_before: res.tokens_before,
                    usage: res.usage,
                    details: res.details,
                }),
                Err(err) => {
                    task_runtime.record_failure();
                    Err(err)
                }
            }
        });

        runtime.store(PrecomputedEntry {
            first_entry_id: first_id,
            keep_entry_id: keep_id,
            model_key,
            tail_limit,
            cancel,
            handle,
        });
    }

    pub(crate) fn compact_v2_prepare_settings(&self, model: &Model) -> CompactionSettings {
        let cfg = self.settings().compact_v2_settings();
        effective_prepare_settings(model, &cfg)
    }

    pub(crate) fn compact_v2_exceeds_threshold(&self, model: &Model) -> bool {
        let prep_settings = self.compact_v2_prepare_settings(model);
        crate::compaction::exceeds_compaction_threshold(&self.session_manager(), model, &prep_settings)
    }

    pub(crate) fn dispose_compact_v2(&self) {
        if let Some(rt) = lock(&self.builtins).compact_v2.as_ref() {
            rt.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_v2_commands_and_settings() {
        assert_eq!(parse_compact_v2_slash("/compactv2"), Some(CompactV2SlashCommand::Run(None)));
        assert_eq!(parse_compact_v2_slash("/compactv2 status"), Some(CompactV2SlashCommand::Status));
        assert_eq!(parse_compact_v2_slash("/compactv2 help"), Some(CompactV2SlashCommand::Help));
        assert_eq!(parse_compact_v2_slash("/compactv2 auto on"), Some(CompactV2SlashCommand::SetAuto(true)));
        assert_eq!(parse_compact_v2_slash("/compactv2 auto off"), Some(CompactV2SlashCommand::SetAuto(false)));
        assert_eq!(parse_compact_v2_slash("/compactv2 bg off"), Some(CompactV2SlashCommand::SetBackground(false)));
        assert_eq!(
            parse_compact_v2_slash("/compactv2 thinking low"),
            Some(CompactV2SlashCommand::SetThinking("low".into()))
        );
        assert_eq!(
            parse_compact_v2_slash("/compactv2 keep 18000"),
            Some(CompactV2SlashCommand::SetKeep("18000".into()))
        );
        assert_eq!(
            parse_compact_v2_slash("/compactv2 reserve auto"),
            Some(CompactV2SlashCommand::SetReserve("auto".into()))
        );
        assert_eq!(
            parse_compact_v2_slash("/compactv2 model openai/gpt-5-mini"),
            Some(CompactV2SlashCommand::SetModel("openai/gpt-5-mini".into()))
        );
        assert_eq!(parse_compact_v2_slash("/compactv2 reset"), Some(CompactV2SlashCommand::Reset));
        assert_eq!(
            parse_compact_v2_slash("/compactv2 keep exact API error strings"),
            Some(CompactV2SlashCommand::Run(Some("keep exact API error strings".into())))
        );
        assert_eq!(
            parse_compact_v2_slash("/compactv2 focus on migration steps"),
            Some(CompactV2SlashCommand::Run(Some("focus on migration steps".into())))
        );
        assert_eq!(parse_compact_v2_slash("/compactv2x"), None);
    }
}
