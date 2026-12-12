//! Radius gateway catalog: the `/v1/config` model list and the legacy copy that older
//! credentials kept in `gatewayConfig`.

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::http::{Hooks, send};
use crate::auth::{AuthError, AuthResult, OAuthCredential};
use crate::types::Model;

pub const DEFAULT_RADIUS_GATEWAY: &str = "https://radius.pi.dev";

/// A gateway's base URL and the models it serves, kept as raw JSON objects.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RadiusGatewayConfig {
    pub base_url: String,
    pub models: Vec<Map<String, Value>>,
    pub decision: Vec<Map<String, Value>>,
    pub images: Vec<Map<String, Value>>,
}

/// Adds `https://` when no http(s) scheme is present and drops trailing slashes.
pub fn normalize_radius_gateway_url(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        value.to_string()
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_string()
}

fn common_model(model: &Value) -> bool {
    model["id"].is_string() && model["name"].is_string() && model["input"].is_array() && model["cost"].is_object()
}

fn sanitize_config(config: &Value) -> Option<RadiusGatewayConfig> {
    let config = config.as_object()?;
    let base_url = config.get("baseUrl")?.as_str()?.to_string();
    let models = config.get("models")?.as_array()?;
    let optional = |key| config.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let models = models.iter().filter(|m| {
        common_model(m) && m["reasoning"].is_boolean() && m["contextWindow"].is_number() && m["maxTokens"].is_number()
    });
    let decision = optional("decision").iter().filter(|m| common_model(m) && m["contextWindow"].is_number());
    let images = optional("images").iter().filter(|m| {
        common_model(m) && m["output"].as_array().is_some_and(|items| items.iter().any(|item| item == "image"))
    });
    Some(RadiusGatewayConfig {
        base_url,
        models: models.filter_map(Value::as_object).cloned().collect(),
        decision: decision.filter_map(Value::as_object).cloned().collect(),
        images: images
            .filter_map(Value::as_object)
            .cloned()
            .map(|mut model| {
                for key in ["input", "output"] {
                    if let Some(items) = model.get_mut(key).and_then(Value::as_array_mut) {
                        items.retain(|item| matches!(item.as_str(), Some("text" | "image")));
                    }
                }
                model
            })
            .collect(),
    })
}

/// The catalog a pre-models-store Radius login saved in the credential.
pub fn radius_credential_config(credential: &OAuthCredential) -> Option<RadiusGatewayConfig> {
    sanitize_config(credential.extra.get("gatewayConfig")?)
}

/// Models of a gateway catalog with `api`, `provider`, and `baseUrl` filled in.
pub fn radius_models_from_config(provider_id: &str, config: &RadiusGatewayConfig) -> Vec<Model> {
    [
        (&config.models, "pi-messages", None),
        (&config.decision, "pi-decision", Some("classifier")),
        (&config.images, "pi-image", Some("image")),
    ]
    .into_iter()
    .flat_map(|(models, api, kind)| {
        models.iter().filter_map(move |model| {
            let mut raw = model.clone();
            raw.insert("api".into(), api.into());
            raw.insert("provider".into(), provider_id.into());
            raw.insert("baseUrl".into(), config.base_url.as_str().into());
            if let Some(kind) = kind {
                raw.insert("type".into(), kind.into());
                if let Some(cost) = raw.get_mut("cost").and_then(Value::as_object_mut) {
                    for field in ["input", "output"] {
                        cost.entry(field).or_insert(Value::from(0));
                    }
                }
            }
            serde_json::from_value(Value::Object(raw)).ok()
        })
    })
    .collect()
}

/// Models from a credential's legacy catalog; empty when it has none.
pub fn radius_models(provider_id: &str, credential: Option<&OAuthCredential>) -> Vec<Model> {
    credential
        .and_then(radius_credential_config)
        .map(|config| radius_models_from_config(provider_id, &config))
        .unwrap_or_default()
}

fn truncate_http_body(body: &str) -> String {
    let trimmed = body.trim();
    // JavaScript slices UTF-16 code units; counting chars is the closest stable equivalent.
    match trimmed.char_indices().nth(512) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

/// Fetches the gateway's `/v1/config` catalog, authenticated when `api_key` is given.
pub async fn load_radius_gateway_config(
    gateway: &str,
    api_key: Option<&str>,
    cancel: &CancellationToken,
) -> AuthResult<RadiusGatewayConfig> {
    load_config(&Hooks::default(), gateway, api_key, cancel).await
}

pub(crate) async fn load_config(
    hooks: &Hooks,
    gateway: &str,
    api_key: Option<&str>,
    cancel: &CancellationToken,
) -> AuthResult<RadiusGatewayConfig> {
    let url = gateway_url(gateway, "/v1/config")?;
    let mut request = hooks.get(&url).header("accept", "application/json");
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let reply = send(request, cancel, None).await?;
    if !reply.ok() {
        return Err(AuthError::other(format!(
            "Could not load Radius config from {gateway}: {}: {}",
            reply.status,
            truncate_http_body(&reply.body)
        )));
    }
    let json = reply.json().map_err(|error| AuthError::other(format!("SyntaxError: {error}")))?;
    sanitize_config(&json).ok_or_else(|| AuthError::other(format!("Invalid Radius config from {gateway}")))
}

/// `new URL(path, gateway)`: an absolute path replaces any path on the gateway URL.
pub(crate) fn gateway_url(gateway: &str, path: &str) -> AuthResult<String> {
    let base =
        reqwest::Url::parse(gateway).map_err(|error| AuthError::other(format!("Invalid URL {gateway}: {error}")))?;
    let url = base.join(path).map_err(|error| AuthError::other(format!("Invalid URL {gateway}: {error}")))?;
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_urls_normalize_like_upstream() {
        assert_eq!(normalize_radius_gateway_url("radius.example.com/"), "https://radius.example.com");
        assert_eq!(normalize_radius_gateway_url("HTTP://localhost:8080//"), "HTTP://localhost:8080");
        assert_eq!(
            gateway_url("https://radius.example.com/prefix", "/v1/oauth").unwrap(),
            "https://radius.example.com/v1/oauth"
        );
    }

    #[test]
    fn credential_catalogs_keep_valid_models_only() {
        let mut credential = OAuthCredential::default();
        let model = serde_json::json!({"id": "m", "name": "M", "reasoning": false, "input": ["text"],
            "cost": {"input": 1, "output": 2}, "contextWindow": 1000, "maxTokens": 100, "extra": true});
        let config = serde_json::json!({"baseUrl": "https://gw/v1", "models": [model, {"id": "broken"}]});
        credential.extra.insert("gatewayConfig".into(), config);
        let models = radius_models("radius", Some(&credential));
        assert_eq!(models.len(), 1);
        assert_eq!((models[0].api.as_str(), models[0].provider.as_str()), ("pi-messages", "radius"));
        assert_eq!(models[0].base_url, "https://gw/v1");
        assert!(radius_models("radius", None).is_empty());
    }

    #[test]
    fn dynamic_catalog_preserves_classifier_and_image_types() {
        let config = sanitize_config(&serde_json::json!({
            "baseUrl": "https://gw.example/v1", "models": [],
            "decision": [{"id":"classifier","name":"Classifier","input":["text"],"contextWindow":4096,"cost":{"input":1.5}}],
            "images": [
                {"id":"valid","name":"Image","input":["text","video"],"output":["image","video"],"cost":{}},
                {"id":"invalid","name":"Invalid","input":["text"],"output":["text"],"cost":{}}
            ]
        }))
        .unwrap();
        let models = radius_models_from_config("radius-fork", &config);
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].api.as_str(), models[0].model_type.as_deref()), ("pi-decision", Some("classifier")));
        assert_eq!((models[1].api.as_str(), models[1].model_type.as_deref()), ("pi-image", Some("image")));
        assert_eq!((models[0].cost.input, models[0].cost.output), (1.5, 0.0));
        assert_eq!(models[1].cost, crate::types::ModelCost::default());
        assert_eq!(models[1].input, ["text"]);
        assert_eq!(models[1].output.as_ref().unwrap(), &["image"]);
        assert!(
            models.iter().all(|model| model.provider == "radius-fork" && model.base_url == "https://gw.example/v1")
        );
    }
}
