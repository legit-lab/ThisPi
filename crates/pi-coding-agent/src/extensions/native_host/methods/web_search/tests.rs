use std::sync::Arc;

use pi_ai::Model;
use pi_ai::auth::{InMemoryCredentialStore, ModelAuth};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::agent_session::model_runtime::ModelRuntimeOptions;

const FIXTURE_KEY: &str = "fixture-only";
const MOCK_TIMEOUT: Duration = Duration::from_secs(5);

async fn receive(listener: &TcpListener) -> (TcpStream, String, Value) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let line_start = head.len();
        assert_ne!(reader.read_line(&mut head).await.unwrap(), 0);
        if &head[line_start..] == "\r\n" {
            break;
        }
    }
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .unwrap()
        .1
        .trim()
        .parse()
        .unwrap();
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    (reader.into_inner(), head, serde_json::from_slice(&body).unwrap())
}

fn base_url(listener: &TcpListener) -> String {
    format!("http://{}/v1", listener.local_addr().unwrap())
}

fn mock_auth(base_url: String) -> RequestAuth {
    RequestAuth {
        model: Model { id: "gpt-5.1".into(), base_url, ..Model::default() },
        auth: ModelAuth { api_key: Some(FIXTURE_KEY.into()), ..ModelAuth::default() },
        env: None,
    }
}

#[test]
fn search_params_and_configured_endpoint_are_closed() {
    for key in ["baseUrl", "headers", "apiKey", "requestBody"] {
        let mut params = json!({"query": "q"});
        params[key] = json!("fixture");
        assert!(serde_json::from_value::<SearchArgs>(params).is_err());
    }
    let malformed: SearchArgs = serde_json::from_value(json!({"query": "q", "urls": ["file:///secret"]})).unwrap();
    assert!(malformed.prompt().is_err());
    assert_eq!(responses_url("https://example.test/v1/").unwrap().as_str(), "https://example.test/v1/responses");
    for url in ["http://example.test/v1", "https://user@127.0.0.1/v1", "https://example.test/v1?key=x"] {
        assert!(responses_url(url).is_err());
    }
    let mut auth = mock_auth("http://127.0.0.1/v1".into());
    auth.auth.headers.insert("HOST".into(), "example.test".into());
    assert!(request_headers(&auth).is_err());
}

#[tokio::test]
async fn model_backed_web_search_resolves_fixture_auth_and_reads_responses_events() {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let models_path = dir.path().join("models.json");
    let configured_url = base_url(&socket);
    tokio::fs::write(
        &models_path,
        json!({"providers": {"web-search-fixture": {
            "api": "openai-responses", "baseUrl": configured_url, "apiKey": FIXTURE_KEY,
            "headers": {"X-Fixture": "configured"}, "models": [{"id": "gpt-5.1"}]
        }}})
        .to_string(),
    )
    .await
    .unwrap();
    let runtime = ModelRuntime::create(ModelRuntimeOptions {
        models_path,
        credentials: Arc::new(InMemoryCredentialStore::new(Default::default())),
        oauth: None,
        credential_env: Arc::new(|_: &str| None),
    })
    .await;
    assert!(runtime.load_error().is_none(), "{:?}", runtime.load_error());
    let model = runtime.get_model("web-search-fixture", "gpt-5.1").unwrap();
    assert_eq!(model.base_url, configured_url);
    let mock = async {
        let (mut stream, head, body) = receive(&socket).await;
        assert!(head.starts_with("POST /v1/responses HTTP/1.1\r\n"), "{head}");
        assert!(head.to_ascii_lowercase().contains("authorization: bearer fixture-only\r\n"), "{head}");
        assert!(head.to_ascii_lowercase().contains("x-fixture: configured\r\n"), "{head}");
        assert_eq!(body["model"], "gpt-5.1");
        assert_eq!(body["input"][0]["content"][0]["text"], "q");
        assert_eq!(body["tools"], json!([{"type": "web_search"}]));
        assert_eq!(body["stream"], true);
        let events = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"native answer\"}\r\n\r\n",
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{",
            "\"url\":\"https://example.test/\",\"title\":\"Fixture\"}}\r\n\r\n",
            "data: {\"type\":\"response.web_search_call.completed\"}\r\n\r\n",
            "data: {\"type\":\"response.completed\",\"response\":{}}\r\n\r\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
            events.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(MOCK_TIMEOUT, async {
        tokio::join!(search_model(&runtime, &model, "q", CancellationToken::new()), mock)
    })
    .await
    .unwrap();
    assert_eq!(
        result.unwrap(),
        json!({
            "text": "native answer", "model": "gpt-5.1", "nativeSearchUsed": true,
            "sources": [{"url": "https://example.test/", "title": "Fixture"}]
        })
    );
}

#[tokio::test]
async fn auth_endpoint_changes_and_http_redirects_never_reach_the_second_server() {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let other = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = base_url(&socket);
    let endpoint = responses_url(&base).unwrap();
    let override_url = base_url(&other);
    for changed_url in [override_url.clone(), format!("{base}/other")] {
        let changed = mock_auth(changed_url);
        let error = request(endpoint.clone(), &changed, "q").await.unwrap_err();
        assert_eq!(error.code, -32602);
    }
    let auth = mock_auth(base);
    let redirect = async {
        let (mut stream, _, _) = receive(&socket).await;
        let response =
            format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {override_url}\r\nContent-Length: 0\r\n\r\n");
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let (result, ()) =
        tokio::time::timeout(MOCK_TIMEOUT, async { tokio::join!(request(endpoint, &auth, "q"), redirect) })
            .await
            .unwrap();
    assert_eq!(result.unwrap_err().message, "Web Search provider returned HTTP 307");
    assert!(tokio::time::timeout(Duration::from_millis(30), other.accept()).await.is_err());
}
