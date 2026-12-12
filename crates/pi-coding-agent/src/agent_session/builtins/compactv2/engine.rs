//! Cache-preserving single-call compaction execution engine for `builtin:compactv2`.

use std::sync::Arc;

use futures::StreamExt;
use pi_agent::StreamFn;
use pi_ai::retry::{RetryEvent, RetryPolicy, retry_assistant_call};
use pi_ai::{
    AssistantMessage, AssistantMessageEvent, ContentBlock, Context, Message, Model, StreamOptions, ThinkingLevel, Tool,
    Usage, UserContent, UserMessage,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_session::AgentSession;
use crate::compaction::prepare::CompactionPreparation;
use crate::compaction::summarize::{RetryEventFn, summarization_failure};
use crate::compaction::utils::{blocks_text, compute_file_lists, format_file_operations};
use crate::compaction::{CompactionResult, CompactionSettings, estimate_tokens};
use crate::messages::convert_to_llm;
use crate::session::usage::combine_usage;
use crate::settings::CompactV2Config;

use super::flatten::{
    SHRINK_STEPS, estimate_context_tokens, estimate_str_tokens, flatten_and_drop_oldest, is_overflow_or_too_large,
};
use super::prompt::{NUDGE_PROMPT, PromptMode, build_prompt, matches_template};

pub(super) const UNKNOWN_WINDOW: u64 = 200_000;
pub(super) const RESERVE_MIN: u64 = 16_000;
const RESERVE_SHARE: f64 = 0.15;
const SUMMARY_OUTPUT_FLOOR: u64 = 16_384;
const OUTPUT_TOKEN_FALLBACK: u64 = 32_000;

pub(super) type ProgressFn = Arc<dyn Fn(usize) + Send + Sync>;

/// Compute the context ceiling before compaction triggers (matches OpenCode v2 `calculateCeiling`).
pub(super) fn calculate_ceiling(context_window: u64, reserve_override: Option<u64>) -> u64 {
    let window = if context_window > 0 { context_window } else { UNKNOWN_WINDOW };
    if let Some(explicit) = reserve_override
        && explicit < window
    {
        return window - explicit;
    }
    let share = ((window as f64) * RESERVE_SHARE).floor() as u64;
    let min_reserve = if window >= 2 * RESERVE_MIN { RESERVE_MIN } else { 0 };
    window.saturating_sub(share.max(min_reserve))
}

/// Convert `CompactV2Config` + model window into standard `CompactionSettings` for `prepare_compaction`.
pub(super) fn effective_prepare_settings(model: &Model, cfg: &CompactV2Config) -> CompactionSettings {
    let window = if model.context_window > 0 { model.context_window } else { UNKNOWN_WINDOW };
    let ceiling = calculate_ceiling(window, cfg.reserve_tokens);
    let reserve = window.saturating_sub(ceiling).max(1);
    CompactionSettings { enabled: true, reserve_tokens: reserve, keep_recent_tokens: cfg.keep_recent_tokens }
}

/// Size `max_tokens` so input + output fits the model's window while preserving room for a complete summary.
fn fit_output_limit(model: &Model, estimated_input: u64) -> Option<u64> {
    let window = model.context_window;
    let model_cap = if model.max_tokens > 0 { model.max_tokens } else { OUTPUT_TOKEN_FALLBACK };
    if window == 0 {
        return Some(model_cap);
    }
    let remaining = window.saturating_sub(estimated_input);
    if remaining == 0 {
        return Some(1_024.min(model_cap));
    }
    let target = remaining.min(model_cap).max(remaining.min(SUMMARY_OUTPUT_FLOOR));
    Some(target.min(model_cap).max(1_024.min(model_cap)))
}

/// Snapshot of the session's live LLM prompt prefix (`system_prompt`, `tools`, `messages`) so the
/// compaction call reuses the exact same provider prompt cache prefix as normal turns.
pub(super) struct PrefixSnapshot {
    pub system_prompt: Option<String>,
    pub tools: Vec<Tool>,
    pub messages: Vec<Message>,
    pub session_id: String,
    pub fast: bool,
}

impl PrefixSnapshot {
    pub fn capture(session: &AgentSession, messages_override: Option<Vec<Message>>) -> Self {
        let (system_prompt, tools, live_messages) = session.with_state(|state| {
            let tools = state.tools.iter().map(|tool| tool.declaration()).collect::<Vec<_>>();
            (state.system_prompt.clone(), tools, state.messages.clone())
        });
        let raw_messages = messages_override.unwrap_or(live_messages);
        let llm_messages = convert_to_llm(&raw_messages);
        let is_transcript = llm_messages.iter().any(|m| matches!(m, Message::System(_)));
        let (system_prompt, tools) = if is_transcript { (None, Vec::new()) } else { (system_prompt, tools) };
        Self {
            system_prompt,
            tools,
            messages: llm_messages,
            session_id: session.session_id(),
            fast: session.fast_mode(),
        }
    }

    fn build_context(&self, messages: Vec<Message>, extra_user: Message) -> Context {
        let mut out = messages;
        out.push(extra_user);
        Context {
            system_prompt: self.system_prompt.as_deref().map(str::to_owned),
            messages: out,
            tools: self.tools.to_vec(),
        }
    }
}

pub(super) struct RunInput<'a> {
    pub preparation: &'a CompactionPreparation,
    pub prefix: PrefixSnapshot,
    pub model: &'a Model,
    pub thinking_level: ThinkingLevel,
    pub custom_instructions: Option<&'a str>,
    pub budget: u64,
    pub overflow_trigger: bool,
    pub stream_fn: StreamFn,
    pub retry: RetryPolicy,
    pub on_retry: RetryEventFn,
    pub cancel: CancellationToken,
    pub on_progress: Option<ProgressFn>,
}

/// Execute OpenCode v2 style compaction:
/// 1. Try the full live prefix untouched (maximum prompt cache hit).
/// 2. If over budget, try the history-only prefix without the retained tail.
/// 3. On budget overflow or provider ContextOverflow/PayloadTooLarge, progressively flatten oldest-first.
/// 4. Verify required template headings and send at most one `NUDGE_PROMPT` if skipped.
pub(super) async fn run_compaction_v2(input: RunInput<'_>) -> anyhow::Result<CompactionResult> {
    let prompt_mode = PromptMode::from_previous(input.preparation.previous_summary.as_deref());
    let prompt_text = build_prompt(prompt_mode, input.custom_instructions);
    let overhead = estimate_str_tokens(&prompt_text) + estimate_str_tokens(NUDGE_PROMPT);
    let history_messages = build_history_messages(input.preparation);

    let window = if input.model.context_window > 0 { input.model.context_window } else { UNKNOWN_WINDOW };
    let summary_room = window.saturating_sub(RESERVE_MIN.min(input.model.max_tokens.max(RESERVE_MIN)));
    let fit_budget = if input.overflow_trigger { input.budget } else { input.budget.max(summary_room) };
    let target_budget = input.budget.saturating_sub(overhead).max(2_048);
    let fit_target = fit_budget.saturating_sub(overhead).max(2_048);

    let mut full_ctx =
        Some(input.prefix.build_context(input.prefix.messages.to_vec(), user_message(prompt_text.to_owned())));
    let mut history_ctx =
        Some(input.prefix.build_context(history_messages.to_vec(), user_message(prompt_text.to_owned())));

    let full_est = full_ctx.as_ref().map_or(0, estimate_context_tokens);
    let history_est = history_ctx.as_ref().map_or(0, estimate_context_tokens);

    let mut as_text = input.overflow_trigger;
    let mut shrink_idx = 0usize;
    let mut shrink_base = full_est.max(history_est).max(target_budget);
    let mut current_target =
        if input.overflow_trigger { ((shrink_base as f64) * SHRINK_STEPS[0]) as u64 } else { target_budget };

    let (summary_text, total_usage) = loop {
        if input.cancel.is_cancelled() {
            anyhow::bail!("Compaction cancelled");
        }
        let (candidate, kind) = if !as_text
            && full_est <= fit_target
            && let Some(ctx) = full_ctx.take()
        {
            (ctx, CandidateKind::FullPrefix)
        } else if !as_text
            && history_est <= target_budget
            && let Some(ctx) = history_ctx.take()
        {
            (ctx, CandidateKind::HistoryPrefix)
        } else {
            as_text = true;
            let flat_source = if history_messages.is_empty() { &input.prefix.messages } else { &history_messages };
            let flat = flatten_and_drop_oldest(flat_source, &prompt_text, current_target)
                .ok_or_else(|| anyhow::anyhow!("Conversation cannot fit within the model context window"))?;
            (flat, CandidateKind::Flattened)
        };

        match send_with_nudge(&input, candidate).await {
            Ok(outcome) => break outcome,
            Err(AttemptError::Overflow { detail, failed_tokens }) => {
                if kind == CandidateKind::FullPrefix && history_ctx.is_some() && history_est < full_est {
                    continue;
                }
                if shrink_idx >= SHRINK_STEPS.len() {
                    anyhow::bail!("{detail}");
                }
                if shrink_idx == 0 {
                    shrink_base = failed_tokens.max(2_048);
                }
                current_target = ((shrink_base as f64) * SHRINK_STEPS[shrink_idx]).max(1_024.0) as u64;
                shrink_idx += 1;
                as_text = true;
            }
            Err(AttemptError::Fatal(error)) => return Err(error),
        }
    };

    let (read_files, modified_files) = compute_file_lists(&input.preparation.file_ops);
    let mut final_summary = summary_text.trim().to_owned();
    final_summary.push_str(&format_file_operations(&read_files, &modified_files));
    let details = Some(json!({
        "readFiles": read_files,
        "modifiedFiles": modified_files,
        "engine": "compactv2",
    }));
    Ok(CompactionResult {
        summary: final_summary,
        first_kept_entry_id: input.preparation.first_kept_entry_id.to_owned(),
        tokens_before: input.preparation.tokens_before,
        estimated_tokens_after: None,
        usage: total_usage,
        details,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CandidateKind {
    FullPrefix,
    HistoryPrefix,
    Flattened,
}

enum AttemptError {
    Overflow { detail: String, failed_tokens: u64 },
    Fatal(anyhow::Error),
}

async fn send_with_nudge(input: &RunInput<'_>, mut context: Context) -> Result<(String, Usage), AttemptError> {
    let est = estimate_context_tokens(&context);
    let first = stream_once(input, &context, est).await?;
    let (first_text, first_usage) = evaluate_response(&first, input.model.context_window, est)?;
    if matches_template(&first_text) && !has_tool_calls(&first) {
        return Ok((first_text, first_usage));
    }

    // One template nudge on the same cached prefix when the model skipped headings or tried a tool call.
    context.messages.push(Message::Assistant(first));
    context.messages.push(user_message(NUDGE_PROMPT.to_owned()));
    let nudge_est = estimate_context_tokens(&context);
    let second = stream_once(input, &context, nudge_est).await?;
    let (second_text, second_usage) = evaluate_response(&second, input.model.context_window, nudge_est)?;
    let combined = combine_usage(&first_usage, &second_usage);

    if has_tool_calls(&second) {
        return Err(AttemptError::Fatal(anyhow::anyhow!("CompactV2 summarization attempted to call a tool")));
    }
    if !matches_template(&second_text) {
        let msg = if second_text.trim().is_empty() {
            "CompactV2 produced no summary"
        } else {
            "CompactV2 summary did not match the required template"
        };
        return Err(AttemptError::Fatal(anyhow::anyhow!(msg)));
    }
    Ok((second_text, combined))
}

async fn stream_once(
    input: &RunInput<'_>,
    context: &Context,
    est_tokens: u64,
) -> Result<AssistantMessage, AttemptError> {
    let is_acp = input.model.api == pi_ai::providers::antigravity_acp::API;
    let temp_acp_session = is_acp.then(crate::session::uuid_v7);
    let session_id = temp_acp_session.as_deref().unwrap_or(input.prefix.session_id.as_str()).to_owned();
    let reasoning =
        (input.thinking_level != ThinkingLevel::Off && input.model.reasoning).then_some(input.thinking_level);
    let base_options = StreamOptions {
        cancel: input.cancel.child_token(),
        max_tokens: fit_output_limit(input.model, est_tokens),
        reasoning,
        fast: input.prefix.fast,
        session_id: Some(session_id),
        // Preserve provider default / session prompt cache retention instead of forcing `CacheRetention::None`.
        cache_retention: None,
        ..StreamOptions::default()
    };

    let stream_fn = &input.stream_fn;
    let model = input.model;
    let on_progress = input.on_progress.as_ref();
    let produce = || {
        let options = base_options.clone();
        let ctx = context.clone();
        async move {
            let mut stream = stream_fn(model, &ctx, options);
            let mut streamed_chars = 0usize;
            let mut final_message: Option<AssistantMessage> = None;
            while let Some(event) = stream.next().await {
                match event {
                    AssistantMessageEvent::TextDelta { delta, .. } => {
                        streamed_chars += delta.len();
                        if let Some(cb) = on_progress {
                            cb(streamed_chars);
                        }
                    }
                    AssistantMessageEvent::Done { message, .. }
                    | AssistantMessageEvent::Error { error: message, .. } => {
                        final_message = Some(message);
                    }
                    _ => {}
                }
            }
            match final_message {
                Some(msg) => msg,
                None => stream.result(model).await,
            }
        }
    };

    let mut on_event = |event: RetryEvent| {
        (input.on_retry)(event);
    };
    let response = retry_assistant_call(produce, Some(&input.retry), &input.cancel, &mut on_event).await;
    if let Some(temp_id) = temp_acp_session {
        pi_ai::providers::antigravity_acp::close_session(&temp_id).await;
    }
    Ok(response)
}

fn evaluate_response(
    response: &AssistantMessage,
    context_window: u64,
    failed_tokens: u64,
) -> Result<(String, Usage), AttemptError> {
    if is_overflow_or_too_large(response, context_window) {
        let detail = response
            .error_message
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Context overflow during CompactV2 summarization")
            .to_owned();
        return Err(AttemptError::Overflow { detail, failed_tokens });
    }
    if let Some(failure) = summarization_failure(response, "CompactV2 summarization") {
        return Err(AttemptError::Fatal(anyhow::anyhow!(failure)));
    }
    Ok((blocks_text(&response.content, "\n"), response.usage))
}

fn has_tool_calls(message: &AssistantMessage) -> bool {
    message.content.iter().any(|block| matches!(block, ContentBlock::ToolCall(_)))
}

fn build_history_messages(preparation: &CompactionPreparation) -> Vec<Message> {
    let mut combined = Vec::new();
    if let Some(prev) = preparation.previous_summary.as_deref() {
        combined.push(user_message(format!(
            "{}{prev}{}",
            crate::messages::COMPACTION_SUMMARY_PREFIX,
            crate::messages::COMPACTION_SUMMARY_SUFFIX
        )));
    }
    combined.extend(convert_to_llm(&preparation.messages_to_summarize));
    combined.extend(convert_to_llm(&preparation.turn_prefix_messages));
    combined
}

fn user_message(text: String) -> Message {
    Message::User(UserMessage {
        content: UserContent::Blocks(vec![ContentBlock::text(text)]),
        timestamp: pi_ai::now_ms(),
    })
}

pub(super) fn estimate_kept_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(estimate_tokens).sum()
}

pub(super) fn resolve_compact_v2_model(
    session: &AgentSession,
    configured: Option<&str>,
    fallback: &Model,
) -> anyhow::Result<Model> {
    let Some(spec) = configured.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(fallback.clone());
    };
    let runtime = session.model_runtime();
    if let Some((provider, id)) = spec.split_once('/')
        && let Some(model) = runtime.get_model(provider, id)
    {
        return Ok(model);
    }
    if let Some(model) =
        runtime.all_models().into_iter().find(|m| m.id.eq_ignore_ascii_case(spec) || m.name.eq_ignore_ascii_case(spec))
    {
        return Ok(model);
    }
    anyhow::bail!("CompactV2 model `{spec}` was not found. Use `/compactv2 model inherit` or a valid `provider/id`.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceiling_matches_opencode_reserve_rules() {
        // 200k window -> 15% = 30k reserve -> 170k ceiling
        assert_eq!(calculate_ceiling(200_000, None), 170_000);
        // 64k window -> 15% = 9.6k < 16k min -> 16k reserve -> 48k ceiling
        assert_eq!(calculate_ceiling(64_000, None), 48_000);
        // Explicit reserve override
        assert_eq!(calculate_ceiling(128_000, Some(20_000)), 108_000);
        // Unknown window falls back to 200k
        assert_eq!(calculate_ceiling(0, None), 170_000);
    }
}
