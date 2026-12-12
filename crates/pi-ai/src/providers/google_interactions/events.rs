use std::collections::HashMap;

use serde_json::Value;

use crate::stream::MessageBuilder;
use crate::types::{ContentBlock, Model, StopReason, Usage};

#[derive(Default)]
pub(super) struct Steps {
    open: HashMap<u64, Block>,
}

#[derive(Clone, Copy)]
enum Block {
    Content(usize),
    Tool(usize),
}

impl Steps {
    pub(super) fn handle(
        &mut self,
        builder: &mut MessageBuilder,
        model: &Model,
        event: &Value,
    ) -> Result<Option<StopReason>, String> {
        match event["event_type"].as_str() {
            Some("interaction.completed") => return complete(builder, model, &event["interaction"]).map(Some),
            Some("error") => {
                return Err(event["error"]["message"].as_str().unwrap_or("Google stream error").into());
            }
            _ => {}
        }
        let Some(index) = event["index"].as_u64() else { return Ok(None) };
        match event["event_type"].as_str() {
            Some("step.start") if !self.open.contains_key(&index) => {
                if let Some(block) = start(builder, &event["step"]) {
                    self.open.insert(index, block);
                }
            }
            Some("step.delta") => {
                if let Some(block) = self.open.get(&index) {
                    delta(builder, *block, &event["delta"]);
                }
            }
            Some("step.stop") => match self.open.remove(&index) {
                Some(Block::Content(content)) => builder.end_text_or_thinking_block(content),
                Some(Block::Tool(handle)) => builder.end_tool_call(handle),
                None => {}
            },
            _ => {}
        }
        Ok(None)
    }
}

fn start(builder: &mut MessageBuilder, step: &Value) -> Option<Block> {
    match step["type"].as_str()? {
        "thought" => {
            let signature = step["signature"].as_str().filter(|signature| !signature.is_empty()).map(str::to_string);
            Some(Block::Content(builder.start_thinking_block(signature)))
        }
        "model_output" => Some(Block::Content(builder.start_text_block())),
        "function_call" => Some(Block::Tool(builder.tool_call_start(step["id"].as_str()?, step["name"].as_str()?))),
        _ => None,
    }
}

fn delta(builder: &mut MessageBuilder, block: Block, delta: &Value) {
    match (block, delta["type"].as_str()) {
        (Block::Content(index), Some("text")) => {
            if let Some(text) = delta["text"].as_str() {
                builder.text_block_delta(index, text);
            }
        }
        (Block::Content(index), Some("thought_summary")) if delta["content"]["type"] == "text" => {
            if let Some(text) = delta["content"]["text"].as_str() {
                builder.thinking_block_delta(index, text);
            }
        }
        (Block::Content(index), Some("thought_signature")) => {
            if let Some(signature) = delta["signature"].as_str()
                && let Some(ContentBlock::Thinking { thinking_signature, .. }) =
                    builder.message_mut().content.get_mut(index)
            {
                thinking_signature.get_or_insert_with(String::new).push_str(signature);
            }
        }
        (Block::Tool(handle), Some("arguments_delta")) => {
            if let Some(arguments) = delta["arguments"].as_str().filter(|arguments| !arguments.is_empty()) {
                builder.tool_call_delta(handle, arguments);
            }
        }
        _ => {}
    }
}

fn complete(builder: &mut MessageBuilder, model: &Model, interaction: &Value) -> Result<StopReason, String> {
    let message = builder.message_mut();
    if message.response_id.is_none() {
        message.response_id = interaction["id"].as_str().map(str::to_string);
    }
    if let Some(usage) = interaction["usage"].as_object() {
        let tokens = |key| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
        let cached = tokens("total_cached_tokens");
        let thought = tokens("total_thought_tokens");
        message.usage = Usage {
            input: tokens("total_input_tokens").saturating_sub(cached),
            output: tokens("total_output_tokens").saturating_add(thought),
            cache_read: cached,
            reasoning: Some(thought),
            total_tokens: tokens("total_tokens"),
            ..Usage::default()
        };
        message.usage.apply_cost(&model.cost);
    }
    let status = interaction["status"].as_str().ok_or("Google interaction completed without a status")?;
    message.raw_stop_reason = Some(status.into());
    match status {
        "completed" => Ok(StopReason::Stop),
        "requires_action" => Ok(StopReason::ToolUse),
        "incomplete" => Ok(StopReason::Length),
        status => Err(format!("Interaction ended with status {status}")),
    }
}
