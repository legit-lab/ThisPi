use serde_json::{Map, Value, json};

use crate::providers::common::transform_messages;
use crate::providers::constrained_sampling::json_schema_tool_parameters;
use crate::registry::StreamOptions;
use crate::simple_options::{clamp_max_tokens_to_context, clamp_thinking_level, provider_thinking_value};
use crate::transcript::{current_system_message, normalize_context, system_message_text};
use crate::types::{ContentBlock, Context, Message, Model, ThinkingLevel, UserContent};

const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

pub(super) fn payload(model: &Model, context: &Context, options: &StreamOptions) -> Result<Value, String> {
    let messages = normalize_context(context);
    let system = current_system_message(&messages);
    let tools = system.as_ref().and_then(|message| message.tools_added.as_deref()).unwrap_or_default();
    let mut body = json!({
        "model": model.id,
        "store": false,
        "stream": true,
        "input": replay(model, &messages),
    });
    if let Some(prompt) = system.as_ref().map(system_message_text).filter(|text| !text.is_empty()) {
        body["system_instruction"] = json!(prompt);
    }

    let mut generation = json!({
        "max_output_tokens": clamp_max_tokens_to_context(model, &messages, options.max_tokens.unwrap_or(model.max_tokens)),
    });
    let level = clamp_thinking_level(model, options.reasoning.unwrap_or(ThinkingLevel::Off));
    if level != ThinkingLevel::Off {
        let value = provider_thinking_value(model, level).unwrap_or_else(|| level.as_str().into()).to_lowercase();
        if !matches!(value.as_str(), "minimal" | "low" | "medium" | "high" | "xhigh") {
            return Err(format!(
                "Unsupported Google thinking level mapping for {}/{}: {} -> {value}",
                model.provider,
                model.id,
                level.as_str()
            ));
        }
        generation["thinking_level"] = json!(value);
        generation["thinking_summaries"] = json!("auto");
    }
    if !tools.is_empty() {
        body["tools"] = json!(
            tools
                .iter()
                .map(|tool| json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": json_schema_tool_parameters(tool, false),
                }))
                .collect::<Vec<_>>()
        );
        if let Some(choice) = &options.tool_choice {
            generation["tool_choice"] = json!(choice);
        }
    }
    body["generation_config"] = generation;
    Ok(body)
}

fn replay(model: &Model, messages: &[Message]) -> Vec<Value> {
    let messages = transform_messages(messages, model, &|id, _| id.into());
    let mut steps = Vec::new();
    for message in messages {
        match message {
            Message::User(user) => {
                let content: Vec<_> = match user.content {
                    UserContent::Text(text) => vec![text_content(&text)],
                    UserContent::Blocks(blocks) => blocks.iter().filter_map(convert_content).collect(),
                };
                if !content.is_empty() {
                    steps.push(json!({"type": "user_input", "content": content}));
                }
            }
            Message::Assistant(assistant) => {
                let mut signed = false;
                for block in assistant.content {
                    match block {
                        ContentBlock::Thinking { thinking, thinking_signature, .. } => {
                            let mut thought = json!({"type": "thought"});
                            if let Some(signature) = thinking_signature.filter(|signature| !signature.is_empty()) {
                                signed = true;
                                thought["signature"] = json!(signature);
                            }
                            if !thinking.trim().is_empty() {
                                thought["summary"] = json!([text_content(&thinking)]);
                            }
                            steps.push(thought);
                        }
                        ContentBlock::Text { text, .. } if !text.is_empty() => {
                            let content = text_content(&text);
                            if let Some(previous) = steps
                                .last_mut()
                                .filter(|step| step["type"] == "model_output")
                                .and_then(|step| step["content"].as_array_mut())
                            {
                                previous.push(content);
                            } else {
                                steps.push(json!({"type": "model_output", "content": [content]}));
                            }
                        }
                        ContentBlock::ToolCall(call) => {
                            if !signed {
                                steps.push(json!({"type": "thought", "signature": SKIP_THOUGHT_SIGNATURE}));
                                signed = true;
                            }
                            steps.push(json!({"type": "function_call", "id": call.id, "name": call.name, "arguments": call.arguments}));
                        }
                        _ => {}
                    }
                }
            }
            Message::ToolResult(result) => {
                let images = result.content.iter().filter(|block| matches!(block, ContentBlock::Image { .. }));
                let text = result.content.iter().filter_map(ContentBlock::as_text).collect::<Vec<_>>().join("\n");
                let mut rich: Vec<_> = images.filter_map(convert_content).collect();
                let value = if rich.is_empty() {
                    json!(text)
                } else {
                    if !text.is_empty() {
                        rich.insert(0, text_content(&text));
                    }
                    json!(rich)
                };
                let mut fields = Map::from_iter([
                    ("type".into(), json!("function_result")),
                    ("call_id".into(), json!(result.tool_call_id)),
                    ("name".into(), json!(result.tool_name)),
                    ("result".into(), value),
                ]);
                if result.is_error {
                    fields.insert("is_error".into(), json!(true));
                }
                steps.push(Value::Object(fields));
            }
            _ => {}
        }
    }
    steps
}

fn text_content(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn convert_content(block: &ContentBlock) -> Option<Value> {
    match block {
        ContentBlock::Text { text, .. } => Some(text_content(text)),
        ContentBlock::Image { mime_type, data } => Some(json!({"type": "image", "mime_type": mime_type, "data": data})),
        _ => None,
    }
}
