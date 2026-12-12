use std::io;
use std::time::Duration;

use futures::{StreamExt, future};
use pi_ai::sse::sse_events;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::{ExtensionRunner, RpcError, internal, invalid};
use crate::agent_session::ModelRuntime;
use crate::agent_session::auth::{RequestAuth, request_auth};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ANSWER_BYTES: usize = 128 * 1024;
const MAX_URL_BYTES: usize = 2048;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    urls: Option<Vec<String>>,
}

impl SearchArgs {
    fn prompt(&self) -> Result<String, RpcError> {
        let query = self.query.trim();
        if query.is_empty() || query.len() > 16 * 1024 {
            return Err(invalid("query must be non-empty and at most 16 KiB"));
        }
        let urls = self.urls.as_deref().unwrap_or_default();
        if urls.len() > 20 || urls.iter().any(|url| http_url(url).is_none()) {
            return Err(invalid("urls must contain at most 20 HTTP or HTTPS URLs without userinfo"));
        }
        if urls.is_empty() {
            Ok(query.to_owned())
        } else {
            Ok(format!("{query}\n\nAlso analyze these URLs:\n{}", urls.join("\n")))
        }
    }
}

fn http_url(raw: &str) -> Option<Url> {
    if raw.len() > MAX_URL_BYTES || raw.chars().any(char::is_whitespace) || raw.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none()).then_some(url)
}

fn responses_url(base_url: &str) -> Result<Url, RpcError> {
    let invalid_url = || invalid("Web Search requires a configured HTTPS endpoint or a loopback HTTP endpoint");
    let mut url = http_url(base_url).ok_or_else(invalid_url)?;
    let loopback = match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    if (url.scheme() != "https" && !loopback) || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid_url());
    }
    url.path_segments_mut().map_err(|()| invalid_url())?.pop_if_empty().push("responses");
    Ok(url)
}

pub(in crate::extensions) async fn search(
    runner: &ExtensionRunner,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let args: SearchArgs = serde_json::from_value(params).map_err(|_| invalid("Expected query and optional urls"))?;
    let prompt = args.prompt()?;
    let session = runner.session().ok_or_else(|| internal("No session"))?;
    let runtime = session.model_runtime();
    let model = session
        .model()
        .and_then(|model| runtime.get_model(&model.provider, &model.id))
        .ok_or_else(|| invalid("No matching Web Search model"))?;
    search_model(runtime, &model, &prompt, cancel).await
}

async fn search_model(
    runtime: &ModelRuntime,
    model: &pi_ai::Model,
    prompt: &str,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    if model.api != "openai-responses" {
        return Err(invalid("This Web Search adapter requires an OpenAI Responses model"));
    }
    let endpoint = responses_url(&model.base_url)?;
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(RpcError::new(-32800, "Web Search cancelled")),
        result = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let auth = request_auth(runtime, model)
                .await
                .map_err(|_| internal("Web Search could not resolve model authentication"))?;
            request(endpoint, &auth, prompt).await
        }) => result.map_err(|_| internal("Web Search timed out"))?,
    }
}

fn request_headers(auth: &RequestAuth) -> Result<HeaderMap, RpcError> {
    let bad_header = || invalid("Invalid configured Web Search header");
    let mut headers = HeaderMap::new();
    for (name, value) in auth.model.headers.iter().chain(&auth.auth.headers) {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad_header())?;
        if matches!(
            name.as_str(),
            "host"
                | "proxy-authorization"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "upgrade"
                | "te"
                | "trailer"
                | "proxy-connection"
        ) {
            return Err(bad_header());
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| bad_header())?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    if let Some(key) = &auth.auth.api_key
        && !headers.contains_key(AUTHORIZATION)
    {
        let mut value = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| bad_header())?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

async fn request(endpoint: Url, auth: &RequestAuth, prompt: &str) -> Result<Value, RpcError> {
    if endpoint != responses_url(&auth.model.base_url)? {
        return Err(invalid("Web Search authentication changed the configured endpoint"));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| internal("Web Search could not start its HTTP client"))?;
    let response = client
        .post(endpoint)
        .headers(request_headers(auth)?)
        .json(&json!({
            "model": auth.model.id,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": prompt}]}],
            "tools": [{"type": "web_search"}], "tool_choice": "required",
            "include": ["web_search_call.action.sources"], "stream": true, "store": false,
        }))
        .send()
        .await
        .map_err(|_| internal("Web Search HTTP request failed"))?;
    if !response.status().is_success() {
        return Err(internal(format!("Web Search provider returned HTTP {}", response.status().as_u16())));
    }
    let body = response.bytes_stream().scan(0_usize, |received, chunk| {
        let bounded = chunk.map_err(io::Error::other).and_then(|bytes| {
            *received += bytes.len();
            if *received > MAX_RESPONSE_BYTES {
                Err(io::Error::other("Web Search response exceeds its byte limit"))
            } else {
                Ok(bytes)
            }
        });
        future::ready(Some(bounded))
    });
    let mut events = Box::pin(sse_events(Box::pin(body)));
    let mut answer = SearchAnswer::default();
    while let Some(event) = events.next().await {
        let event = event.map_err(|_| internal("Web Search response could not be read within its byte limit"))?;
        if event.data.is_empty() || event.data == "[DONE]" {
            continue;
        }
        let value = serde_json::from_str(&event.data).map_err(|_| internal("Invalid Web Search event"))?;
        if answer.consume(&value)? {
            return Ok(json!({
                "text": answer.text, "sources": answer.sources, "model": auth.model.id,
                "nativeSearchUsed": answer.search_used
            }));
        }
    }
    Err(internal("Web Search stream ended before completion"))
}

#[derive(Serialize)]
struct Source {
    url: String,
    title: String,
}

#[derive(Default)]
struct SearchAnswer {
    text: String,
    sources: Vec<Source>,
    search_used: bool,
}

impl SearchAnswer {
    fn add_source(&mut self, source: &Value) {
        let Some(url) = source["url"].as_str() else { return };
        if self.sources.len() < 32 && http_url(url).is_some() && !self.sources.iter().any(|source| source.url == url) {
            let title = source["title"]
                .as_str()
                .filter(|title| !title.is_empty() && title.len() <= 512 && !title.chars().any(char::is_control))
                .unwrap_or(url);
            self.sources.push(Source { url: url.to_owned(), title: title.to_owned() });
        }
    }

    fn add_text(&mut self, text: &Value) -> Result<(), RpcError> {
        if let Some(delta) = text.as_str() {
            if self.text.len() + delta.len() > MAX_ANSWER_BYTES {
                return Err(internal("Web Search answer exceeds its byte limit"));
            }
            self.text.push_str(delta);
        }
        Ok(())
    }

    fn consume(&mut self, event: &Value) -> Result<bool, RpcError> {
        match event["type"].as_str() {
            Some("response.output_text.delta") => self.add_text(&event["delta"])?,
            Some("response.output_text.annotation.added") => self.add_source(&event["annotation"]),
            Some("response.web_search_call.completed") => self.search_used = true,
            Some("response.output_item.done") => self.collect_item(&event["item"]),
            Some("response.completed") => {
                let completed = &event["response"]["output"];
                let text_missing = self.text.is_empty();
                for item in values(completed) {
                    self.collect_item(item);
                    if text_missing {
                        for part in values(&item["content"]).filter(|part| part["type"] == "output_text") {
                            self.add_text(&part["text"])?;
                        }
                    }
                }
                if self.text.trim().is_empty() {
                    return Err(internal("Web Search provider returned no answer"));
                }
                return Ok(true);
            }
            Some("response.failed" | "response.incomplete" | "error") => {
                return Err(internal("Web Search provider did not complete the request"));
            }
            _ => {}
        }
        Ok(false)
    }

    fn collect_item(&mut self, item: &Value) {
        if item["type"] == "web_search_call" {
            self.search_used |= item["status"] == "completed";
            for source in values(&item["action"]["sources"]) {
                self.add_source(source);
            }
        }
        for part in values(&item["content"]) {
            for annotation in values(&part["annotations"]) {
                self.add_source(annotation);
            }
        }
    }
}

fn values(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

#[cfg(test)]
mod tests;
