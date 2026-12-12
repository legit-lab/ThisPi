//! Stateless Google Interactions transport for Google AI Ultra.

mod errors;
mod events;
mod replay;
#[cfg(test)]
mod tests;

use futures::StreamExt;

use self::events::Steps;
use crate::identity::identity_headers;
use crate::providers::common::{HttpRequest, header_map};
use crate::providers::http_stream::{ResponseReport, SendConfig, hooked_events, send};
use crate::registry::{ApiProvider, StreamOptions};
use crate::request::apply_payload_hook;
use crate::retry::{ProviderRequestError, ProviderRetryOptions, retry_provider_request};
use crate::stream::{AssistantMessageEventStream, MessageBuilder, event_channel};
use crate::types::{Context, Model, StopReason};

pub struct GoogleInteractions;

impl ApiProvider for GoogleInteractions {
    fn stream(&self, model: &Model, context: &Context, options: StreamOptions) -> AssistantMessageEventStream {
        let request = build_request(model, context, &options);
        let (sender, stream) = event_channel();
        let model = model.clone();
        tokio::spawn(async move {
            let mut builder = MessageBuilder::new(&model, sender);
            let result = tokio::select! {
                biased;
                _ = options.cancel.cancelled() => Err(String::new()),
                result = run(&mut builder, &model, &options, request) => result,
            };
            match result {
                _ if options.cancel.is_cancelled() => builder.fail(StopReason::Aborted, "Request was aborted"),
                Ok(reason) => builder.finish_with_reason(reason),
                Err(error) => builder.fail(StopReason::Error, error),
            }
        });
        stream
    }
}

fn build_request(model: &Model, context: &Context, options: &StreamOptions) -> Result<HttpRequest, String> {
    let mut defaults = identity_headers(model, options.identity.as_ref());
    defaults.extend([("accept", "text/event-stream".into()), ("content-type", "application/json".into())]);
    let headers = header_map(defaults, model, options);
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .is_some_and(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty());
    if !bearer {
        return Err(format!("No credentials for provider: {}", model.provider));
    }
    let base = match model.base_url.trim().trim_end_matches('/') {
        "" => "https://generativelanguage.googleapis.com/v1beta",
        base => base,
    };
    Ok(HttpRequest {
        url: format!("{base}/interactions:createPerUserQuota"),
        headers,
        body: replay::payload(model, context, options)?,
    })
}

async fn run(
    builder: &mut MessageBuilder,
    model: &Model,
    options: &StreamOptions,
    request: Result<HttpRequest, String>,
) -> Result<StopReason, String> {
    let mut request = request?;
    request.body = apply_payload_hook(request.body, options.on_payload.as_ref(), model).await;
    let response = send_interaction(&request, model, options).await.map_err(|error| error.message)?;
    builder.start();
    let mut steps = Steps::default();
    let mut events = std::pin::pin!(hooked_events(response, model, options));
    while let Some(event) = events.next().await {
        let event = event?;
        let data = event.data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let event = serde_json::from_str(data).map_err(|error| format!("Invalid Google stream event: {error}"))?;
        if let Some(reason) = steps.handle(builder, model, &event)? {
            return Ok(reason);
        }
    }
    Err("Google stream ended before interaction.completed".into())
}

async fn send_interaction(
    request: &HttpRequest,
    model: &Model,
    options: &StreamOptions,
) -> Result<reqwest::Response, ProviderRequestError> {
    let once = SendConfig {
        max_retries: 0,
        report: ResponseReport::Always,
        timeout: options
            .timeout_ms
            .filter(|ms| *ms > 0)
            .map(|ms| (ms, format!("Google response headers timed out after {ms}ms"))),
    };
    let retry = ProviderRetryOptions {
        max_retries: options.max_retries.unwrap_or_default(),
        max_retry_delay_ms: options.max_retry_delay_ms,
        cancel: Some(&options.cancel),
        no_retry_statuses: &[],
    };
    // The shared HTTP request reads the bounded error body; classify it before deciding to retry.
    retry_provider_request(
        || async { send(request, model, options, &once).await.map_err(|error| errors::classify(error, &model.id)) },
        retry,
    )
    .await
}
