//! Progressive oldest-first transcript flattening for overflow fallback, mirroring OpenCode v2's
//! `flattenAndDropOldest`. Only used when the cache-preserving request exceeds the context budget.

use pi_ai::{
    AssistantMessage, ContentBlock, Context, Message, StopReason, UserContent, UserMessage, is_context_overflow,
};

use crate::compaction::utils::SUMMARIZATION_SYSTEM_PROMPT;
use crate::messages::COMPACTION_SUMMARY_PREFIX;

pub(super) const SHRINK_STEPS: [f64; 4] = [0.85, 0.70, 0.50, 0.35];
const TRANSCRIPT_CLIP_CHARS: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
enum Level {
    Full = 0,
    OutputsClipped = 1,
    OutputsRemoved = 2,
    UserOnly = 3,
    Omitted = 4,
}

const ALL_LEVELS: [Level; 5] =
    [Level::Full, Level::OutputsClipped, Level::OutputsRemoved, Level::UserOnly, Level::Omitted];

pub(super) fn estimate_str_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

fn estimate_user_content_tokens(content: &UserContent) -> u64 {
    match content {
        UserContent::Text(text) => estimate_str_tokens(text),
        UserContent::Blocks(blocks) => blocks.iter().map(estimate_block_tokens).sum(),
    }
}

pub(super) fn estimate_message_tokens(message: &Message) -> u64 {
    match message {
        Message::System(sys) => estimate_user_content_tokens(&sys.content),
        Message::User(user) => estimate_user_content_tokens(&user.content),
        Message::Assistant(assistant) => assistant.content.iter().map(estimate_block_tokens).sum(),
        Message::ToolResult(result) => result.content.iter().map(estimate_block_tokens).sum::<u64>() + 16,
        Message::Custom(custom) => {
            serde_json::to_string(&custom.fields).map_or(0, |serialized| estimate_str_tokens(&serialized))
        }
    }
}

fn estimate_block_tokens(block: &ContentBlock) -> u64 {
    match block {
        ContentBlock::Text { text, .. } => estimate_str_tokens(text),
        ContentBlock::Thinking { thinking, .. } => estimate_str_tokens(thinking),
        ContentBlock::ToolCall(call) => {
            let args_len = serde_json::to_string(&call.arguments).map_or(0, |s| s.len() as u64);
            (call.name.len() as u64 + args_len).div_ceil(4) + 8
        }
        ContentBlock::Image { .. } => 1_500,
    }
}

pub(super) fn estimate_context_tokens(context: &Context) -> u64 {
    let sys = context.system_prompt.as_deref().map_or(0, estimate_str_tokens);
    let tools: u64 = context
        .tools
        .iter()
        .map(|tool| {
            let schema_len = serde_json::to_string(&tool.parameters).map_or(0, |s| s.len() as u64);
            (tool.name.len() as u64 + tool.description.len() as u64 + schema_len).div_ceil(4)
        })
        .sum();
    let messages: u64 = context.messages.iter().map(estimate_message_tokens).sum();
    sys + tools + messages
}

/// Whether `response` failed because the prompt exceeded the provider's context or payload limit.
pub(super) fn is_overflow_or_too_large(response: &AssistantMessage, context_window: u64) -> bool {
    if is_context_overflow(response, (context_window > 0).then_some(context_window)) {
        return true;
    }
    if response.stop_reason != StopReason::Error {
        return false;
    }
    let Some(msg) = response.error_message.as_deref() else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    [
        "payload too large",
        "request entity too large",
        "request_too_large",
        "413",
        "prompt is too long",
        "context length exceeded",
        "maximum context length",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_previous_checkpoint(message: &Message) -> bool {
    let Message::User(user) = message else { return false };
    match &user.content {
        UserContent::Text(text) => text.starts_with(COMPACTION_SUMMARY_PREFIX),
        UserContent::Blocks(blocks) => blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text, .. } if text.starts_with(COMPACTION_SUMMARY_PREFIX))),
    }
}

/// Clip `value` to `TRANSCRIPT_CLIP_CHARS` keeping start and end intact on UTF-8 boundaries.
fn clip_text(value: &str) -> String {
    let total_chars = value.chars().count();
    if total_chars <= TRANSCRIPT_CLIP_CHARS {
        return value.to_owned();
    }
    let half = TRANSCRIPT_CLIP_CHARS / 2;
    let omitted = total_chars - TRANSCRIPT_CLIP_CHARS;
    let start_end = value.char_indices().nth(half).map_or(value.len(), |(idx, _)| idx);
    let tail_start = value.char_indices().nth(total_chars - half).map_or(0, |(idx, _)| idx);
    format!("{}\n[… {omitted} characters omitted …]\n{}", &value[..start_end], &value[tail_start..])
}

fn flatten_message(message: &Message, level: Level) -> String {
    if level == Level::Omitted || matches!(message, Message::System(_)) {
        return String::new();
    }
    if level >= Level::UserOnly && !matches!(message, Message::User(_)) {
        return String::new();
    }
    match message {
        Message::User(user) => {
            let mut lines = Vec::new();
            match &user.content {
                UserContent::Text(text) if !text.trim().is_empty() => {
                    let rendered = if level >= Level::UserOnly { clip_text(text) } else { text.to_owned() };
                    lines.push(format!("[User]: {rendered}"));
                }
                UserContent::Blocks(blocks) => {
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text, .. } if !text.trim().is_empty() => {
                                let rendered = if level >= Level::UserOnly { clip_text(text) } else { text.to_owned() };
                                lines.push(format!("[User]: {rendered}"));
                            }
                            ContentBlock::Image { .. } if level < Level::UserOnly => {
                                lines.push("[image omitted]".into());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            lines.join("\n")
        }
        Message::Assistant(assistant) => {
            let mut lines = Vec::new();
            for block in &assistant.content {
                match block {
                    ContentBlock::Text { text, .. } if !text.trim().is_empty() => {
                        lines.push(format!("[Assistant]: {text}"));
                    }
                    ContentBlock::ToolCall(call) => {
                        let args = serde_json::to_string(&call.arguments).unwrap_or_default();
                        let rendered = if level >= Level::OutputsRemoved { clip_text(&args) } else { args };
                        lines.push(format!("[Assistant tool call]: {}({rendered})", call.name));
                    }
                    _ => {}
                }
            }
            lines.join("\n")
        }
        Message::ToolResult(result) => {
            let label = if result.is_error { "Tool error" } else { "Tool result" };
            if level >= Level::OutputsRemoved {
                return format!("[{label} ({}) omitted]", result.tool_name);
            }
            let text = result
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    ContentBlock::Image { .. } => Some("[image omitted]"),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let rendered = if level >= Level::OutputsClipped { clip_text(&text) } else { text };
            format!("[{label} ({})]: {rendered}", result.tool_name)
        }
        _ => String::new(),
    }
}

/// Progressively shorten exchanges oldest-first to fit within `target_tokens` without ever dropping
/// the previous checkpoint or the newest exchange.
pub(super) fn flatten_and_drop_oldest(messages: &[Message], prompt_text: &str, target_tokens: u64) -> Option<Context> {
    let lead_end = messages.iter().rposition(is_previous_checkpoint).map_or(0, |idx| idx + 1);
    let lead: Vec<Message> =
        messages[..lead_end].iter().filter(|m| !matches!(m, Message::System(_))).cloned().collect();

    let mut groups: Vec<Vec<&Message>> = Vec::new();
    for msg in &messages[lead_end..] {
        if matches!(msg, Message::System(_)) {
            continue;
        }
        if matches!(msg, Message::User(_)) || groups.is_empty() {
            groups.push(vec![msg]);
        } else if let Some(last) = groups.last_mut() {
            last.push(msg);
        }
    }

    let exchanges: Vec<[String; 5]> = groups
        .into_iter()
        .map(|group| {
            ALL_LEVELS.map(|level| {
                group
                    .iter()
                    .map(|msg| flatten_message(msg, level))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        })
        .filter(|renders| !renders[0].is_empty())
        .collect();

    if exchanges.is_empty() && lead.is_empty() {
        return None;
    }

    let note = |omitted: usize| -> String {
        if omitted == 0 {
            String::new()
        } else {
            format!("[{omitted} older {} omitted]\n\n", if omitted == 1 { "exchange" } else { "exchanges" })
        }
    };
    let size = |text: &str| -> u64 { if text.is_empty() { 0 } else { estimate_str_tokens(text) + 1 } };

    let lead_tokens: u64 = lead.iter().map(estimate_message_tokens).sum();
    let overhead = estimate_str_tokens(SUMMARIZATION_SYSTEM_PROMPT)
        + lead_tokens
        + estimate_str_tokens(prompt_text)
        + estimate_str_tokens(&note(exchanges.len()));
    let room = target_tokens.saturating_sub(overhead);

    let mut levels = vec![Level::Full; exchanges.len()];
    let mut total: u64 = exchanges.iter().map(|renders| size(&renders[0])).sum();
    let newest = exchanges.len().saturating_sub(1);

    for &next_level in &ALL_LEVELS[1..] {
        for idx in 0..exchanges.len() {
            if total <= room {
                break;
            }
            if idx == newest && exchanges[idx][next_level as usize].is_empty() {
                continue;
            }
            let current_size = size(&exchanges[idx][levels[idx] as usize]);
            let next_size = size(&exchanges[idx][next_level as usize]);
            total = total.saturating_sub(current_size).saturating_add(next_size);
            levels[idx] = next_level;
        }
    }

    if total > room && !exchanges.is_empty() {
        // Still over room: clip the newest exchange as a last resort so we never drop it completely.
        let last_rendered = &exchanges[newest][levels[newest] as usize];
        let max_chars = (room.saturating_mul(4) as usize).max(512);
        let kept_newest = if last_rendered.chars().count() > max_chars {
            let cut = last_rendered.char_indices().nth(max_chars).map_or(last_rendered.len(), |(i, _)| i);
            format!("{}…", &last_rendered[..cut])
        } else {
            last_rendered.to_owned()
        };
        let omitted = exchanges.len().saturating_sub(1);
        let mut out_messages = lead;
        let transcript = format!("{}{kept_newest}", note(omitted));
        out_messages.push(user_text_message(format!("<conversation>\n{transcript}\n</conversation>\n\n{prompt_text}")));
        return Some(Context {
            system_prompt: Some(SUMMARIZATION_SYSTEM_PROMPT.into()),
            messages: out_messages,
            tools: Vec::new(),
        });
    }

    let omitted = levels.iter().enumerate().filter(|(idx, lvl)| exchanges[*idx][**lvl as usize].is_empty()).count();
    let body = exchanges
        .iter()
        .enumerate()
        .map(|(idx, renders)| renders[levels[idx] as usize].as_str())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let mut out_messages = lead;
    let combined = if body.is_empty() {
        prompt_text.to_owned()
    } else {
        format!("<conversation>\n{}{body}\n</conversation>\n\n{prompt_text}", note(omitted))
    };
    out_messages.push(user_text_message(combined));

    Some(Context { system_prompt: Some(SUMMARIZATION_SYSTEM_PROMPT.into()), messages: out_messages, tools: Vec::new() })
}

fn user_text_message(text: String) -> Message {
    Message::User(UserMessage {
        content: UserContent::Blocks(vec![ContentBlock::text(text)]),
        timestamp: pi_ai::now_ms(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ai::ToolResultMessage;

    fn user(text: &str) -> Message {
        Message::User(UserMessage { content: UserContent::Text(text.into()), timestamp: 0 })
    }

    fn tool_res(name: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: name.into(),
            content: vec![ContentBlock::text(text)],
            details: None,
            is_error: false,
            timestamp: 0,
            duration_ms: None,
            usage: None,
            nested_calls: None,
        })
    }

    #[test]
    fn flattens_oldest_first_and_never_drops_newest_exchange() {
        let huge = "x".repeat(8_000);
        let messages = vec![
            user("first old task"),
            tool_res("read", &huge),
            user("second middle task"),
            tool_res("bash", &huge),
            user("newest critical request"),
        ];
        let ctx = flatten_and_drop_oldest(&messages, "Summarize.", 600).expect("must produce context");
        let rendered = format!("{:?}", ctx.messages);
        assert!(rendered.contains("newest critical request"), "newest exchange must survive: {rendered}");
        assert!(rendered.contains("omitted"), "older bulky tool outputs should shrink: {rendered}");
    }

    #[test]
    fn preserves_previous_checkpoint_at_front() {
        let checkpoint = user(&format!("{COMPACTION_SUMMARY_PREFIX}\n## Objective\n- Preserve me"));
        let messages = vec![checkpoint, user("follow-up task")];
        let ctx = flatten_and_drop_oldest(&messages, "Update.", 2_000).unwrap();
        assert_eq!(ctx.messages.len(), 2);
        let first = format!("{:?}", ctx.messages[0]);
        assert!(first.contains("Preserve me"), "{first}");
    }
}
