use serde_json::{Value, json};

use super::super::{
    ExportTheme, ExportTool, HtmlExportOptions, SessionData, export_from_file, export_session_html, generate_html,
};

#[test]
fn native_html_is_static_and_preserves_session_data() {
    let attack = "</style><script>alert(1)</script><img src=x onerror=alert(1)>";
    let data = SessionData {
        header: json!({"id": attack, "cwd": "C:\\work", "timestamp": "2026-12-10T00:00:00.000Z"})
            .as_object()
            .unwrap()
            .clone(),
        entries: vec![
            json!({"type":"message", "id":"root", "parentId":null, "message":{"role":"user", "content":[
                {"type":"text", "text":attack},
                {"type":"image", "mimeType":"image/png","data":"iVBORw0KGgo="},
                {"type":"image", "mimeType":"image/svg+xml","data":"PHN2Zz4="},
                {"type":"image", "mimeType":"image/png","data":"A\" onerror=\"alert(1)"},
            ]}}),
            json!({"type":"message", "id":"side", "parentId":"root", "message":{"role":"user", "content":"Other branch"}}),
            json!({"type":"message", "id":"reply", "parentId":"root", "message":{"role":"assistant", "model":"faux", "content":[
                {"type":"thinking","thinking":"Consider this & that"},
                {"type":"toolCall","id":"call","name":"sample","arguments":{"value":9007199254740993u64}},
            ]}}),
            json!({"type":"message", "id":"result", "parentId":"reply", "message":{"role":"toolResult", "toolCallId":"call",
                "toolName":"sample", "content":[{"type":"text", "text":"tool output"}], "details":{"flag":true}}}),
        ],
        leaf_id: Some(json!("result")),
        system_prompt: Some("A system prompt".into()),
        tools: Some(vec![ExportTool {
            name: "sample".into(),
            description: None,
            parameters: json!({"type":"object"}),
        }]),
        ..SessionData::default()
    };
    let mut theme = ExportTheme::light();
    theme.colors.push(("invalid".into(), attack.into()));
    let html = generate_html(&data, &theme);
    assert!(!html.contains("<script"));
    assert!(!html.contains("<img src=x"));
    assert!(!html.contains("--invalid:"));
    assert!(html.contains(&format!("--exportPageBg: {};", theme.backgrounds()[0])));
    assert!(html.contains("<details><summary>Thinking</summary>"));
    assert!(html.contains("Consider this &amp; that"));
    assert!(html.contains("<details><summary>Tool call: sample</summary>"));
    assert!(html.contains("<details><summary>Result: sample</summary>"));
    assert!(html.contains("<summary>System Prompt</summary>"));
    assert!(html.contains("<summary>Available Tools</summary>"));
    assert!(html.contains("data:image/png;base64,iVBORw0KGgo="));
    assert_eq!(html.matches("<img ").count(), 1);
    let (transcript, remaining) = html.split_once("<summary>Other session entries</summary>").unwrap();
    assert!(transcript.contains("tool output") && !transcript.contains("Other branch"));
    assert!(remaining.starts_with("<article class=\"user\">"));
    let (_, source) = html.split_once("<summary>Session data (JSON)</summary><pre>").unwrap();
    let (source, _) = source.split_once("</pre>").unwrap();
    let decoded = source
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&amp;", "&");
    assert_eq!(serde_json::from_str::<Value>(&decoded).unwrap(), data.to_json());
}

#[test]
fn native_html_file_exports_use_static_transcript_without_losing_unlinked_entries() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("session.jsonl");
    let output = temp.path().join("session.html");
    std::fs::write(
        &input,
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"session\"}\n",
            "{\"type\":\"message\",\"id\":\"reply\",\"parentId\":\"reply\",\"message\":{\"role\":\"assistant\",\"content\":\"A reply\"}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"An unlinked prompt\"}}\n",
        ),
    )
    .unwrap();
    let options = HtmlExportOptions::default();
    assert_eq!(export_session_html(&input, output.to_str(), &options).unwrap(), output);
    let html = std::fs::read_to_string(&output).unwrap();
    assert!(html.contains("<h2>Transcript</h2>"));
    assert!(html.contains("<div class=\"text\">An unlinked prompt</div>"));
    assert!(!html.contains("<script"));
    assert_eq!(export_from_file(input.to_str().unwrap(), output.to_str(), &options.theme).unwrap(), output);
    assert_eq!(std::fs::read_to_string(&output).unwrap(), html);

    let mut data = SessionData::from_snapshot(super::super::SessionSnapshot::load(&input).unwrap());
    data.leaf_id = Some(json!("reply"));
    let cyclic = generate_html(&data, &options.theme);
    assert_eq!(cyclic.matches("<div class=\"text\">A reply</div>").count(), 1);
    assert!(cyclic.contains("<summary>Other session entries</summary>"));
}
