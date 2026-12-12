//! OpenRouter's dedicated and chat-completions image endpoints.

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::{AssistantImages, ImagesApi, ImagesContext, ImagesOptions, ImagesStopReason};
use crate::classify::shared::{endpoint, error_message, failure};
use crate::request::{
    HttpRequest, MAX_PROVIDER_ERROR_BODY_CHARS, SendOptions, apply_payload_hook, build_headers, post_json,
    truncate_error_text,
};
use crate::retry::ProviderRequestError;
use crate::types::{ContentBlock, Model, Usage};

/// Image generation through OpenRouter's dedicated image endpoint.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenRouterImages;

pub(super) struct OpenRouterChatImages;

#[derive(Clone, Copy)]
enum Endpoint {
    Images,
    Chat,
}

impl ImagesApi for OpenRouterImages {
    fn generate_images(
        &self,
        model: &Model,
        context: &ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        generate(model, context, options, Endpoint::Images)
    }
}

impl ImagesApi for OpenRouterChatImages {
    fn generate_images(
        &self,
        model: &Model,
        context: &ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        generate(model, context, options, Endpoint::Chat)
    }
}

fn generate(
    model: &Model,
    context: &ImagesContext,
    options: ImagesOptions,
    endpoint: Endpoint,
) -> BoxFuture<'static, AssistantImages> {
    let (model, context) = (model.clone(), context.clone());
    Box::pin(async move {
        let mut output = AssistantImages::new(&model);
        if let Err(error) = run(&model, &context, &options, &mut output, endpoint).await {
            output.stop_reason =
                if options.request.cancel.is_cancelled() { ImagesStopReason::Aborted } else { ImagesStopReason::Error };
            output.error_message = Some(images_error_message(&error));
        }
        output
    })
}

async fn run(
    model: &Model,
    context: &ImagesContext,
    options: &ImagesOptions,
    output: &mut AssistantImages,
    kind: Endpoint,
) -> Result<(), ProviderRequestError> {
    let (path, body) = match kind {
        Endpoint::Images => ("images", build_image_params(model, context, options)?),
        Endpoint::Chat => ("chat/completions", build_chat_params(model, context, options)),
    };
    let options = &options.request;
    let Some(api_key) = options.api_key.as_deref().filter(|key| !key.is_empty()) else {
        return Err(failure(format!("No API key for provider: {}", model.provider)));
    };
    let mut defaults = crate::identity::identity_headers(model, options.identity.as_ref());
    defaults.push(("authorization", format!("Bearer {api_key}")));
    defaults.push(("content-type", "application/json".into()));
    defaults.push(("accept", "application/json".into()));
    let headers = build_headers(defaults, &model.headers, &options.headers, &options.suppressed_headers);
    let body = apply_payload_hook(body, options.on_payload.as_ref(), model).await;
    let request = HttpRequest { url: endpoint(&model.base_url, path), headers, body };
    let send = SendOptions { label: Some("OpenRouter"), ..SendOptions::from_request(options, 0) };
    let (response, body) = post_json(&request, &send).await?;
    if let Some(on_response) = &options.on_response {
        on_response(&response, model);
    }
    if !body.is_object() {
        return Err(failure("Provider returned an unexpected response"));
    }
    if let Some(usage) = body["usage"].as_object() {
        output.usage = Some(parse_usage(usage, model, kind));
    }
    match kind {
        Endpoint::Images => parse_images_response(&body, output),
        Endpoint::Chat => parse_chat_response(&body, output),
    }
}

fn build_image_params(
    model: &Model,
    context: &ImagesContext,
    options: &ImagesOptions,
) -> Result<Value, ProviderRequestError> {
    let prompt = context.input.iter().filter_map(ContentBlock::as_text).collect::<Vec<_>>().join("\n\n");
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(failure("Image generation request requires a text prompt"));
    }
    let mut body = json!({"model": model.id, "prompt": prompt, "response_format": "b64_json"});
    add_image_options(&mut body, "resolution", options);
    let input: Vec<Value> = context.input.iter().filter_map(image_reference).collect();
    if !input.is_empty() {
        body["input_references"] = json!(input);
    }
    Ok(body)
}

fn add_image_options(body: &mut Value, resolution_key: &str, options: &ImagesOptions) {
    for (key, value) in [("aspect_ratio", &options.aspect_ratio), (resolution_key, &options.size)] {
        if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
            body[key] = json!(value);
        }
    }
}

fn image_reference(block: &ContentBlock) -> Option<Value> {
    match block {
        ContentBlock::Image { data, mime_type } => {
            Some(json!({ "type": "image_url", "image_url": { "url": format!("data:{mime_type};base64,{data}") } }))
        }
        _ => None,
    }
}

fn build_chat_params(model: &Model, context: &ImagesContext, options: &ImagesOptions) -> Value {
    let content: Vec<Value> = context
        .input
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(json!({ "type": "text", "text": text })),
            other => image_reference(other),
        })
        .collect();
    let with_text = model.output.as_ref().is_some_and(|output| output.iter().any(|modality| modality == "text"));
    let modalities = if with_text { json!(["image", "text"]) } else { json!(["image"]) };
    let mut body = json!({
        "model": model.id,
        "messages": [{ "role": "user", "content": content }],
        "stream": false,
        "modalities": modalities,
    });
    let mut config = json!({});
    add_image_options(&mut config, "image_size", options);
    if config != json!({}) {
        body["image_config"] = config;
    }
    body
}

fn response_failure(value: &Value) -> Option<ProviderRequestError> {
    if let Some(message) = value["message"].as_str().map(str::trim).filter(|message| !message.is_empty()) {
        return Some(failure(message));
    }
    let code = &value["code"];
    if let Some(code) = code.as_str().map(str::trim).filter(|code| !code.is_empty()) {
        return Some(failure(format!("Provider error ({code})")));
    }
    code.as_number().map(|code| failure(format!("Provider error ({code})")))
}

fn parse_images_response(body: &Value, output: &mut AssistantImages) -> Result<(), ProviderRequestError> {
    if let Some(error) = response_failure(&body["error"]) {
        return Err(error);
    }
    let images = body["data"]
        .as_array()
        .filter(|images| !images.is_empty())
        .ok_or_else(|| failure("Provider returned no images"))?;
    let mut blocks = Vec::new();
    for image in images {
        let Some(data) = image["b64_json"].as_str().filter(|data| !data.is_empty()) else { continue };
        let content = parse_data_url(data)
            .or_else(|| Some((image["media_type"].as_str().map(str::trim).filter(|mime| !mime.is_empty())?, data)))
            .ok_or_else(|| failure("Provider returned an image without a media type"))?;
        blocks.push(ContentBlock::Image { mime_type: content.0.into(), data: content.1.into() });
    }
    if blocks.is_empty() {
        return Err(failure("Provider returned no inline image data"));
    }
    output.output = blocks;
    Ok(())
}

fn parse_chat_response(body: &Value, output: &mut AssistantImages) -> Result<(), ProviderRequestError> {
    output.response_id = body["id"].as_str().filter(|id| !id.is_empty()).map(String::from);
    let choice = body.pointer("/choices/0").filter(|choice| choice.is_object());
    if let Some(error) =
        choice.and_then(|choice| response_failure(&choice["error"])).or_else(|| response_failure(&body["error"]))
    {
        return Err(error);
    }
    let choice = choice.ok_or_else(|| failure("Provider returned no choices"))?;
    if let Some(reason) = choice["finish_reason"].as_str().filter(|reason| !matches!(*reason, "" | "stop" | "end")) {
        let detail = choice["native_finish_reason"]
            .as_str()
            .filter(|native| !native.is_empty() && *native != reason)
            .map_or_else(String::new, |native| format!(" (native_finish_reason: {native})"));
        return Err(failure(format!("Provider finish_reason: {reason}{detail}")));
    }
    let message = &choice["message"];
    if let Some(text) = message.get("content").and_then(Value::as_str).filter(|text| !text.is_empty()) {
        output.output.push(ContentBlock::text(text));
    }
    let images = message.get("images").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    for image in images {
        let url = image.get("image_url").and_then(|url| url.as_str().or_else(|| url.get("url")?.as_str()));
        if let Some((mime_type, data)) = url.and_then(parse_data_url) {
            output.output.push(ContentBlock::Image { data: data.into(), mime_type: mime_type.into() });
        }
    }
    Ok(())
}

/// `^data:([^;]+);base64,(.+)$`, where `.` stops at line terminators.
fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let (mime_type, rest) = url.strip_prefix("data:")?.split_once(';')?;
    let data = rest.strip_prefix("base64,")?;
    let line_break = |character: char| matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    (!mime_type.is_empty() && !data.is_empty() && !data.contains(line_break)).then_some((mime_type, data))
}

/// JavaScript truthiness of an optional JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn parse_usage(raw: &Map<String, Value>, model: &Model, kind: Endpoint) -> Usage {
    let tokens = |value: Option<&Value>| value.and_then(Value::as_f64).filter(|n| *n >= 0.0).map(|n| n as u64);
    let count = |value| tokens(value).unwrap_or_default();
    let details = raw.get("prompt_tokens_details");
    let prompt_tokens = count(raw.get("prompt_tokens"));
    let reported_cached = count(details.and_then(|details| details.get("cached_tokens")));
    let cache_write = count(details.and_then(|details| details.get("cache_write_tokens")));
    let cache_read = reported_cached.saturating_sub(cache_write);
    let input = prompt_tokens.saturating_sub(cache_read).saturating_sub(cache_write);
    let output = count(raw.get("completion_tokens"));
    let details = raw.get("completion_tokens_details");
    let mut usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning: Some(count(details.and_then(|details| details.get("reasoning_tokens")))),
        image_output: tokens(details.and_then(|details| details.get("image_tokens"))),
        total_tokens: input
            .saturating_add(output)
            .saturating_add(cache_read)
            .saturating_add(cache_write)
            .max(count(raw.get("total_tokens"))),
        ..Usage::default()
    };
    usage.apply_cost(&model.cost);
    if raw.get("is_byok").is_some_and(Value::is_boolean) {
        crate::providers::openrouter_cost::apply_openrouter_reported_cost(&mut usage, &Value::Object(raw.clone()));
    } else if matches!(kind, Endpoint::Images)
        && let Some(cost) = raw.get("cost").and_then(Value::as_f64).filter(|cost| *cost >= 0.0)
    {
        usage.cost.total = cost;
        usage.cost.total_from_provider = Some(true);
    }
    usage
}

fn images_error_message(error: &ProviderRequestError) -> String {
    match (error.status, &error.body) {
        (Some(status), Some(body)) if !error.aborted && !error.message.starts_with("Server requested ") => {
            sdk_error_message(status, body)
        }
        _ => error_message(error, None),
    }
}

/// The OpenAI SDK's message for a failed response, as upstream `formatProviderError` shows it:
/// `<status>: <error JSON>` when the `error` object adds detail, else `<status> <message>`.
fn sdk_error_message(status: u16, body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let error = parsed.as_ref().and_then(|parsed| parsed.get("error"));
    let detail = match error {
        Some(error) if truthy(error.get("message")) => match &error["message"] {
            Value::String(message) => message.clone(),
            other => other.to_string(),
        },
        Some(error) if truthy(Some(error)) => error.to_string(),
        _ if parsed.is_none() => body.to_string(),
        _ => String::new(),
    };
    let message = match detail.is_empty() {
        true => format!("{status} status code (no body)"),
        false => format!("{status} {detail}"),
    };
    let error_body = error
        .filter(|error| error.as_object().is_some_and(|fields| !fields.is_empty()))
        .map(|error| truncate_error_text(error.to_string().trim(), MAX_PROVIDER_ERROR_BODY_CHARS));
    match error_body {
        Some(error_body) if !message.contains(&error_body) => format!("{status}: {error_body}"),
        _ => message,
    }
}
