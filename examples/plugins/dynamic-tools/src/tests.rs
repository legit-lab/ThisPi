use super::*;
use pi_ext_sdk::test_util::{TestHost, ctx};

fn command(args: &str) -> Value {
    json!({"name": "add-echo-tool", "args": args, "ctx": ctx()})
}

#[test]
fn names_follow_the_upstream_normalization() {
    assert_eq!(normalize_tool_name(" \u{feff}K_1\t").as_deref(), Some("k_1"));
    for bad in ["", " ", "two words", "with-dash", "é", "\u{85}ok"] {
        assert_eq!(normalize_tool_name(bad), None, "input {bad:?}");
    }
}

async fn expect_registration(host: &mut TestHost, id: u64, name: &str, label: &str, prefix: &str) {
    let (request, _) = host.expect_request("tools.getAll").await;
    host.answer(&request, json!([])).await;
    let (request, params) = host.expect_request("register.tool").await;
    assert_eq!(params["name"], name);
    assert_eq!(params["label"], label);
    assert_eq!(params["parameters"]["required"], json!(["message"]));
    assert_eq!(params["promptSnippet"], format!("Echo back user-provided text with {} prefix", prefix.trim()));
    assert_eq!(params["promptGuidelines"][0], "Use echo_session when the user asks for exact echo output.");
    host.answer(&request, Value::Null).await;
    expect_notice(host, id, "info", &format!("Registered dynamic tool: {name}")).await;
}

async fn expect_notice(host: &mut TestHost, id: u64, kind: &str, message: &str) {
    let (request, params) = host.expect_request("ui.notify").await;
    assert_eq!(params, json!({"message": message, "type": kind}));
    host.answer(&request, Value::Null).await;
    assert!(host.expect_response(id).await.get("error").is_none());
}

async fn execute(host: &mut TestHost, id: u64, name: &str, params: Value) -> Value {
    host.drive(
        id,
        "tool.execute",
        json!({"name": name, "toolCallId": "call", "params": params, "ctx": ctx()}),
        |method, _| {
            panic!("unexpected host request: {method}");
        },
    )
    .await
}

#[tokio::test]
async fn registers_only_after_initialization_and_echoes_text_and_details() {
    let mut host = TestHost::start(extension());
    let registrations = host.initialize().await;
    assert!(registrations["tools"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(registrations["events"], json!(["session_start"]));
    assert_eq!(registrations["commands"][0]["name"], "add-echo-tool");

    host.request(1, "event", json!({"name": "session_start", "event": {}, "ctx": ctx()})).await;
    expect_registration(&mut host, 1, "echo_session", "Echo Session", "[session] ").await;
    host.request(2, "command.run", command("  MiXeD_2 ")).await;
    expect_registration(&mut host, 2, "mixed_2", "Echo mixed_2", "[mixed_2] ").await;

    for (id, name, prefix) in [(3, "echo_session", "[session] "), (4, "mixed_2", "[mixed_2] ")] {
        let response = execute(&mut host, id, name, json!({"message": "  Merhaba\n"})).await;
        assert_eq!(response["result"]["content"], json!([{"type": "text", "text": format!("{prefix}  Merhaba\n")}]));
        assert_eq!(response["result"]["details"], json!({"tool": name, "prefix": prefix}));
    }
    let invalid = execute(&mut host, 5, "mixed_2", json!({})).await;
    assert_eq!(invalid["error"]["code"], pi_ext_sdk::code::INVALID_PARAMS);
    host.finish().await.unwrap();
}

#[tokio::test]
async fn warns_without_registering_invalid_or_taken_names() {
    let mut host = TestHost::start(extension());
    host.initialize().await;
    host.request(1, "command.run", command("has-dash")).await;
    expect_notice(&mut host, 1, "warning", USAGE).await;

    host.request(2, "command.run", command("read")).await;
    let (request, _) = host.expect_request("tools.getAll").await;
    host.answer(&request, json!([{"name": "read"}])).await;
    expect_notice(&mut host, 2, "warning", "Tool already registered: read").await;

    host.request(3, "command.run", command("echo_test")).await;
    expect_registration(&mut host, 3, "echo_test", "Echo echo_test", "[echo_test] ").await;
    host.request(4, "command.run", command("ECHO_TEST")).await;
    let (request, _) = host.expect_request("tools.getAll").await;
    host.answer(&request, json!([])).await;
    expect_notice(&mut host, 4, "warning", "Tool already registered: echo_test").await;
    host.finish().await.unwrap();
}
