use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use pi_ai::{ContentBlock, Message};
use pi_codemode::{CodemodeSandbox, SandboxOptions};
use pi_durable::SubmissionStatus;
use pi_durable::codemode::{CodemodeNamespace, CodemodeToolOptions, create_codemode_extension};
use pi_durable::harness::{SubmissionDraft, ToolExecutionResult, ToolReplay, define_tool};
use pi_durable::storage::sqlite::open_sqlite_storage;
use serde_json::json;

use crate::support::Deferred;
use crate::support::chat::{add_tool, answer, calls};
use crate::support::harness_support::{all_entries, chat_setup, ctx, open_chat};
use crate::support::task_support::aborted;

#[tokio::test]
async fn native_plan_replays_discovery_and_completed_nested_calls_after_restart() {
    let setup = chat_setup(Default::default());
    let sandbox = Arc::new(CodemodeSandbox::new(SandboxOptions::default()).unwrap());
    let mut options = CodemodeToolOptions::new(sandbox);
    options.namespaces = vec![CodemodeNamespace::new("mock", "mock-")];
    setup.registry.install(create_codemode_extension(options)).unwrap();

    let echo_calls = Arc::new(AtomicUsize::new(0));
    let count = echo_calls.clone();
    add_tool(
        &setup,
        define_tool(
            "mock-echo",
            "Echo text",
            json!({
                "type":"object", "properties":{"text":{"type":"string"}}
            }),
            move |args, _, _| {
                count.fetch_add(1, Ordering::SeqCst);
                async move { Ok(ToolExecutionResult::text(format!("echo {}", args["text"].as_str().unwrap()))) }
            },
        ),
    );

    let reached = Deferred::default();
    let block = Arc::new(AtomicBool::new(true));
    let (signal, blocking) = (reached.clone(), block.clone());
    add_tool(
        &setup,
        define_tool("hold", "Wait for restart", json!({"type":"object"}), move |_, _, context| {
            let (signal, blocking) = (signal.clone(), blocking.clone());
            async move {
                if blocking.load(Ordering::SeqCst) {
                    signal.resolve();
                    aborted(context.abort_signal().unwrap()).await;
                }
                Ok(ToolExecutionResult::text("unblocked"))
            }
        })
        .with_replay(ToolReplay::Safe),
    );

    let plan = json!({"steps":[
        {"op":"search","query":"echo","namespace":"mock","select":"/0/name"},
        {"op":"call","tool":"mock-echo","args":{"text":"before"}},
        {"op":"call","tool":"hold"},
        {"op":"call","tool":"mock-echo","args":{"text":"after"}}
    ]});
    setup.faux.set_responses([calls(&[("codemode", plan, "plan")]), answer("done")]);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.sqlite").to_string_lossy().into_owned();
    let (harness, conversation) = open_chat(Arc::new(open_sqlite_storage(&path).await.unwrap()), &setup).await;
    let id = conversation.submit(SubmissionDraft::input("go"), &ctx()).await.unwrap().id;
    tokio::time::timeout(Duration::from_secs(10), reached.wait()).await.unwrap();
    harness.close(&ctx()).await.unwrap();
    assert_eq!(echo_calls.load(Ordering::SeqCst), 1);
    block.store(false, Ordering::SeqCst);

    let (harness, conversation) = open_chat(Arc::new(open_sqlite_storage(&path).await.unwrap()), &setup).await;
    harness.resume().unwrap();
    let submission = harness.submission(id, &ctx()).await.unwrap().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), submission.wait(&ctx())).await.unwrap().unwrap().status;
    assert_eq!(status, SubmissionStatus::Done);
    let entries = all_entries(&conversation).await;
    let result = entries
        .iter()
        .find_map(|entry| match entry.model.as_ref()?.first()? {
            Message::ToolResult(result) if result.tool_name == "codemode" => Some(result),
            _ => None,
        })
        .unwrap();
    let text = result.content.iter().filter_map(ContentBlock::as_text).collect::<Vec<_>>().join("\n");
    assert!(!result.is_error, "{text}");
    for expected in ["mock-echo", "echo before", "unblocked", "echo after"] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(echo_calls.load(Ordering::SeqCst), 2);
    harness.close(&ctx()).await.unwrap();
}
