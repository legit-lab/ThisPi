use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::{AssistantImages, ImagesApi, ImagesContext, ImagesOptions, ImagesStopReason};
use crate::classify::shared::{endpoint, error_message, failure, post_classifier_request};
use crate::request::parse_pi_usage;
use crate::retry::ProviderRequestError;
use crate::types::{ContentBlock, Model};

const LABEL: &str = "Pi Image";

pub(super) struct PiImage;

impl ImagesApi for PiImage {
    fn generate_images(
        &self,
        model: &Model,
        context: &ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        let (model, context) = (model.clone(), context.clone());
        Box::pin(async move {
            let mut output = AssistantImages::new(&model);
            if let Err(error) = run(&model, &context, &options, &mut output).await {
                output.stop_reason = if options.request.cancel.is_cancelled() {
                    ImagesStopReason::Aborted
                } else {
                    ImagesStopReason::Error
                };
                output.error_message = Some(error_message(&error, Some("Pi Image error")));
            }
            output
        })
    }
}

async fn run(
    model: &Model,
    context: &ImagesContext,
    options: &ImagesOptions,
    output: &mut AssistantImages,
) -> Result<(), ProviderRequestError> {
    if !model.supports_images() && context.input.iter().any(|part| matches!(part, ContentBlock::Image { .. })) {
        return Err(failure(format!("{LABEL} model {} does not support image input", model.id)));
    }
    let mut wire = Map::new();
    for (key, value) in
        [("aspectRatio", &options.aspect_ratio), ("size", &options.size), ("sessionId", &options.session_id)]
    {
        if let Some(value) = value {
            wire.insert(key.into(), json!(value));
        }
    }
    if let Some(metadata) = &options.metadata {
        wire.insert("metadata".into(), json!(metadata));
    }
    let mut body = json!({"model": model.id, "context": context});
    if !wire.is_empty() {
        body["options"] = Value::Object(wire);
    }
    let body =
        post_classifier_request(LABEL, endpoint(&model.base_url, "image"), model, body, &options.request, &[]).await?;
    output.response_id = body["responseId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
    output.usage = parse_pi_usage(body.get("usage"), model);
    let blocks =
        body["output"].as_array().ok_or_else(|| failure(format!("{LABEL} returned an unexpected response")))?;
    output.output =
        blocks.iter().enumerate().map(|(index, block)| parse_block(block, index)).collect::<Result<_, _>>()?;
    Ok(())
}

fn parse_block(block: &Value, index: usize) -> Result<ContentBlock, ProviderRequestError> {
    let part = |name: &str| block[name].as_str().filter(|value| !value.is_empty());
    let message = match (block.is_object(), block["type"].as_str()) {
        (false, _) => "an invalid output block",
        (_, Some("text")) => {
            if let Some(text) = block["text"].as_str() {
                return Ok(ContentBlock::text(text));
            }
            "an invalid text block"
        }
        (_, Some("image")) => {
            if let Some((data, mime_type)) = part("data").zip(part("mimeType")) {
                return Ok(ContentBlock::Image { data: data.into(), mime_type: mime_type.into() });
            }
            "an invalid image block"
        }
        _ => "an unknown output block type",
    };
    Err(failure(format!("{LABEL} returned {message} at index {index}")))
}
