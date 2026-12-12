use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::GoogleInteractions;
use crate::providers::mock_http::{MockHttp, Reply};
use crate::providers::mock_server::{
    MockResponse, MockServer, cancel_after_first_text, collect, frame, kinds, test_model,
};
use crate::registry::{ApiProvider, StreamOptions, payload_hook};
use crate::types::{ContentBlock, Context, Message, Model, StopReason, ThinkingLevel, Tool, ToolResultMessage};

fn model(url: &str) -> Model {
    test_model("google-interactions", "google-ai-ultra", &format!("{url}/v1beta/"))
}

fn options() -> StreamOptions {
    StreamOptions {
        headers: BTreeMap::from([("AuThOrIzAtIoN".into(), "Bearer mock-token".into())]),
        env: BTreeMap::from([("no_proxy".into(), "127.0.0.1".into())]),
        ..StreamOptions::default()
    }
}

fn context() -> Context {
    Context { messages: vec![Message::user("hi")], ..Default::default() }
}

fn start(index: u64, step: Value) -> String {
    frame(None, &json!({"event_type": "step.start", "index": index, "step": step}))
}

fn delta(index: u64, delta: Value) -> String {
    frame(Some("step.delta"), &json!({"event_type": "step.delta", "index": index, "delta": delta}))
}

fn stop(index: u64) -> String {
    frame(None, &json!({"event_type": "step.stop", "index": index}))
}

fn complete(status: &str) -> String {
    frame(
        None,
        &json!({"event_type": "interaction.completed", "interaction": {
            "id": "int-id", "status": status,
            "usage": {"total_input_tokens": 100, "total_cached_tokens": 20, "total_output_tokens": 30, "total_thought_tokens": 10, "total_tokens": 140}
        }}),
    )
}

fn result(id: &str, content: Vec<ContentBlock>, is_error: bool) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: "read".into(),
        content,
        is_error,
        timestamp: 0,
        details: None,
        usage: None,
        nested_calls: None,
        duration_ms: None,
    })
}

#[tokio::test]
async fn streams_interleaved_steps_with_usage_then_replays_the_signed_turn() {
    let server = MockHttp::start(vec![
        Reply::sse(vec![
            start(9, json!({"type":"thought", "signature":"sig-"})),
            start(3, json!({"type":"model_output"})),
            delta(9, json!({"type":"thought_signature", "signature":"one"})),
            delta(3, json!({"type":"text", "text":"checking"})),
            delta(9, json!({"type":"thought_summary", "content":{"type":"text","text":"Plan"}})),
            start(21, json!({"type":"function_call", "id":"call_1", "name":"read"})),
            delta(21, json!({"type":"arguments_delta", "arguments":"{\"path\":\"a"})),
            stop(3),
            stop(9),
            delta(21, json!({"type":"arguments_delta", "arguments":".txt\"}"})),
            stop(21),
            complete("requires_action"),
        ]),
        Reply::sse(vec![complete("completed")]),
    ])
    .await;
    let model = model(&server.base_url);
    let schema = json!({"type":"object", "properties":{"path":{"type":"string"}}});
    let mut context = Context {
        system_prompt: Some("system note".into()),
        tools: vec![Tool::new("read", "Read file", schema.clone())],
        ..context()
    };
    let options = StreamOptions {
        reasoning: Some(ThinkingLevel::Medium),
        max_tokens: Some(1024),
        tool_choice: Some("any".into()),
        ..options()
    };
    let (events, message) = collect(GoogleInteractions.stream(&model, &context, options)).await;
    assert_eq!(
        kinds(&events),
        [
            "start",
            "thinking_start",
            "text_start",
            "text_delta",
            "thinking_delta",
            "toolcall_start",
            "toolcall_delta",
            "text_end",
            "thinking_end",
            "toolcall_delta",
            "toolcall_end",
            "done"
        ]
    );
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    assert_eq!(message.response_id.as_deref(), Some("int-id"));
    assert_eq!(message.raw_stop_reason.as_deref(), Some("requires_action"));
    assert_eq!(message.usage.input, 80);
    assert_eq!(message.usage.output, 40);
    assert_eq!(message.usage.reasoning, Some(10));
    assert_eq!(message.usage.cache_read, 20);
    assert_eq!(message.usage.total_tokens, 140);
    assert!((message.usage.cost.total - 170.0 / 1e6).abs() < 1e-12);
    assert_eq!(message.tool_calls().next().unwrap().arguments["path"], "a.txt");

    let request = server.request(0);
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1beta/interactions:createPerUserQuota");
    assert_eq!(request.headers["authorization"], "Bearer mock-token");
    assert_eq!(request.headers["accept"], "text/event-stream");
    assert_eq!(request.headers["content-type"], "application/json");
    assert!(!request.headers.contains_key("x-goog-api-key"));
    assert_eq!(
        request.json(),
        json!({
            "model":"test-model", "store":false, "stream":true, "system_instruction":"system note",
            "tools":[{"type":"function", "name":"read", "description":"Read file", "parameters":schema}],
            "input":[{"type":"user_input", "content":[{"type":"text", "text":"hi"}]}],
            "generation_config":{"thinking_level":"medium","thinking_summaries":"auto","max_output_tokens":1024,"tool_choice":"any"}
        })
    );

    context.messages.push(Message::Assistant(message));
    context.messages.push(result("call_1", vec![ContentBlock::text("not found")], true));
    let (_, message) = collect(GoogleInteractions.stream(&model, &context, self::options())).await;
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(
        server.request(1).json()["input"],
        json!([
            {"type":"user_input","content":[{"type":"text","text":"hi"}]},
            {"type":"thought","signature":"sig-one","summary":[{"type":"text","text":"Plan"}]},
            {"type":"model_output","content":[{"type":"text","text":"checking"}]},
            {"type":"function_call","id":"call_1","name":"read","arguments":{"path":"a.txt"}},
            {"type":"function_result","call_id":"call_1","name":"read","result":"not found","is_error":true}
        ])
    );
}

#[tokio::test]
async fn foreign_turn_uses_one_bypass_and_preserves_result_images() {
    let server = MockHttp::start(vec![Reply::sse(vec![complete("completed")])]).await;
    let model = model(&server.base_url);
    let foreign_model = Model { id: "different".into(), ..model.clone() };
    let mut foreign = crate::types::AssistantMessage::empty(&foreign_model);
    foreign.stop_reason = StopReason::ToolUse;
    foreign.content = vec![
        ContentBlock::Thinking {
            thinking: "foreign".into(),
            thinking_signature: Some("foreign-signature".into()),
            redacted: false,
        },
        ContentBlock::text("a"),
        ContentBlock::text("b"),
        ContentBlock::ToolCall(crate::types::ToolCall { id: "one".into(), name: "read".into(), ..Default::default() }),
        ContentBlock::ToolCall(crate::types::ToolCall { id: "two".into(), name: "read".into(), ..Default::default() }),
    ];
    let image = ContentBlock::Image { data: "YQ==".into(), mime_type: "image/png".into() };
    let mut context = context();
    context.messages.extend([
        Message::Assistant(foreign),
        result("one", vec![ContentBlock::text("first"), image, ContentBlock::text("second")], false),
        result("two", vec![ContentBlock::text("ok")], false),
    ]);
    let (_, message) = collect(GoogleInteractions.stream(&model, &context, options())).await;
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(
        server.request(0).json()["input"],
        json!([
            {"type":"user_input","content":[{"type":"text","text":"hi"}]},
            {"type":"model_output","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]},
            {"type":"thought","signature":"skip_thought_signature_validator"},
            {"type":"function_call","id":"one","name":"read","arguments":{}},
            {"type":"function_call","id":"two","name":"read","arguments":{}},
            {"type":"function_result","call_id":"one","name":"read","result":[
                {"type":"text","text":"first\nsecond"},{"type":"image","mime_type":"image/png","data":"YQ=="}
            ]},
            {"type":"function_result","call_id":"two","name":"read","result":"ok"}
        ])
    );
}

#[tokio::test]
async fn eof_error_and_incomplete_completion_emit_one_terminal_event() {
    let server = MockHttp::start(vec![
        Reply::sse(vec![start(1, json!({"type":"model_output"})), "data: [DONE]\n\n".into()]),
        Reply::sse(vec![frame(None, &json!({"event_type":"error","error":{"message":"broken wire"}}))]),
        Reply::sse(vec![complete("failed")]),
        Reply::sse(vec![complete("incomplete")]),
    ])
    .await;
    let model = model(&server.base_url);
    for expected in
        ["Google stream ended before interaction.completed", "broken wire", "Interaction ended with status failed"]
    {
        let (events, message) = collect(GoogleInteractions.stream(&model, &context(), options())).await;
        assert_eq!(events.iter().filter_map(|event| event.final_message()).count(), 1);
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.error_message.as_deref(), Some(expected));
    }
    let (_, message) = collect(GoogleInteractions.stream(&model, &context(), options())).await;
    assert_eq!(message.stop_reason, StopReason::Length);
    assert_eq!(message.raw_stop_reason.as_deref(), Some("incomplete"));
}

#[tokio::test]
async fn cancel_interrupts_a_stalled_stream() {
    let server = MockServer::start(MockResponse::SseThenHang(vec![
        start(7, json!({"type":"model_output"})),
        delta(7, json!({"type":"text","text":"partial"})),
    ]))
    .await;
    let options = options();
    let cancel = options.cancel.clone();
    let stream = GoogleInteractions.stream(&model(&server.base_url), &context(), options);
    let message = cancel_after_first_text(stream, cancel).await;
    assert_eq!(message.stop_reason, StopReason::Aborted);
    assert_eq!(message.content[0].as_text(), Some("partial"));
}

#[tokio::test]
async fn retries_per_minute_429_but_not_allowance_or_unavailable_model() {
    let server = MockHttp::start(vec![
        Reply::json(429, &json!({"error":{"message":"Per-minute rate limit exceeded"}})).header("retry-after", "0"),
        Reply::sse(vec![complete("completed")]),
        Reply::text(429, "text/event-stream",
            "event: error\ndata: {\"error\":{\"message\":\"Quota exhausted\",\"details\":[{\"@type\":\"type.googleapis.com/google.rpc.QuotaFailure\",\"violations\":[{\"quotaId\":\"RequestsPerMonth\",\"quotaValue\":\"50\"}]}]}}\n\n")
            .header("x-should-retry", "true").header("retry-after-ms", "0"),
        Reply::json(429, &json!([{"error":{"message":"Rate limit exceeded for model id (limit: 0 requests per day)"}}]))
            .header("retry-after-ms", "0"),
    ])
    .await;
    let model = model(&server.base_url);
    let status = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::clone(&status);
    let options = StreamOptions {
        max_retries: Some(1),
        timeout_ms: Some(2000),
        on_response: Some(Arc::new(move |response, _| hook.lock().unwrap().push(response.status))),
        ..options()
    };
    let (_, first) = collect(GoogleInteractions.stream(&model, &context(), options.clone())).await;
    assert_eq!(first.stop_reason, StopReason::Stop);
    for expected in ["Monthly Google AI Ultra allowance reached", "is not available on the Google AI Ultra plan"] {
        let (_, failure) = collect(GoogleInteractions.stream(&model, &context(), options.clone())).await;
        assert_eq!(failure.stop_reason, StopReason::Error);
        assert!(failure.error_message.unwrap().contains(expected));
    }
    assert_eq!(server.requests().len(), 4);
    assert_eq!(*status.lock().unwrap(), [429, 200, 429, 429]);
}

#[tokio::test]
async fn missing_bearer_does_not_send_and_hooks_see_wire_shapes() {
    let server =
        MockServer::start(MockResponse::SseThenHang(vec![complete("completed"), "data: [DONE]\n\n".into()])).await;
    let model = model(&server.base_url);
    let unauthenticated = StreamOptions { api_key: Some("not-oauth".into()), ..Default::default() };
    let (events, message) = collect(GoogleInteractions.stream(&model, &context(), unauthenticated)).await;
    assert_eq!(kinds(&events), ["error"]);
    assert!(message.error_message.unwrap().contains("No credentials"));
    assert!(server.requests().is_empty());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::clone(&seen);
    let options = StreamOptions {
        on_payload: Some(payload_hook(|payload, _| {
            assert_eq!(payload["store"], false);
            let mut edited = payload.clone();
            edited["generation_config"]["max_output_tokens"] = json!(42);
            Some(edited)
        })),
        on_provider_stream_event: Some(Arc::new(move |event, _| {
            hook.lock().unwrap().push(event["event_type"].as_str().unwrap().to_string());
        })),
        ..options()
    };
    let stream = GoogleInteractions.stream(&model, &context(), options);
    let (_, message) = tokio::time::timeout(Duration::from_secs(5), collect(stream)).await.unwrap();
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(*seen.lock().unwrap(), ["interaction.completed"]);
    assert_eq!(server.requests()[0].body["generation_config"]["max_output_tokens"], 42);
}
