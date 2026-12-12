use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pi_agent::{AgentTool, ToolReach};
use pi_codemode::{
    CodemodeErrorKind, CodemodeNestedCallStatus, CodemodeSandbox, CodemodeTool, CodemodeToolInfo, ExecuteOptions,
    NestedToolOutcome, SandboxFunction, SandboxOptions,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::support::{FakeHost, result_text, text_outcome};

#[tokio::test]
async fn native_plan_discovers_exact_names_and_chains_a_projected_structured_value() {
    let host = Arc::new(FakeHost::standard().tool(
        CodemodeToolInfo {
            output_schema: Some(json!({"type": "object"})),
            ..CodemodeToolInfo::new("make-echo-args", "construct echo arguments", json!({"type": "object"}))
        },
        |_| NestedToolOutcome {
            structured_content: Some(json!({"input": {"text": "from prior step"}, "discard": "hidden"})),
            ..text_outcome("fallback")
        },
    ));
    let tool = CodemodeTool::new(host, Default::default());
    assert!(tool.constrained_sampling().is_none());
    assert!(tool.description().contains("sequential JSON plan"));
    let plan = json!({"steps": [
        {"op": "search", "query": "construct echo arguments", "limit": 1, "select": "/0/name"},
        {"op": "call", "tool": "make-echo-args", "select": "/input", "show": false},
        {"op": "call", "tool": "echo", "args_from": ""}
    ]});
    assert_eq!(tool.reaches_tools(&plan), Some(ToolReach::All));
    assert_eq!(
        tool.reaches_tools(&json!({"steps": [{"op": "call", "tool": "make-echo-args"}]})),
        Some(ToolReach::Words(vec!["make-echo-args".into()]))
    );
    let output = tool.run("plan", &plan.to_string(), CancellationToken::new(), None).await.unwrap();
    assert!(!output.is_error, "{output:?}");
    let text = result_text(&output);
    assert!(text.contains("make-echo-args") && text.contains("echo: from prior step"), "{text}");
    assert!(!text.contains("hidden"));
    assert_eq!(
        output.details.calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>(),
        ["make-echo-args", "echo"]
    );
    assert!(output.details.calls.iter().all(|call| call.status == CodemodeNestedCallStatus::Ok));
}

#[tokio::test]
async fn native_plan_validates_before_effects_and_never_runs_javascript() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let host = Arc::new(FakeHost::default().tool(
        CodemodeToolInfo::new("count", "record call", json!({"type": "object"})),
        move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            text_outcome("counted")
        },
    ));
    let tool = CodemodeTool::new(host, Default::default());
    let too_many = json!({"steps": vec![json!({"op":"call","tool":"count"});65]}).to_string();
    let too_large = json!({"steps": [{"op":"call","tool":"count","args":{"data":"x".repeat(256 * 1024)}}]}).to_string();
    for source in [
        "await tools.count({})",
        r#"{"code":"return 1"}"#,
        r#"{"steps":[{"op":"call","tool":"count"},{"op":"call","tool":"count","select":"/~z"}]}"#,
        r#"{"steps":[{"op":"call","tool":"count","args_from":""}]}"#,
        r#"{"steps":[{"op":"call","tool":"count"}],"timeout_ms":300001}"#,
        &too_many,
        &too_large,
    ] {
        assert!(tool.run("plan", source, CancellationToken::new(), None).await.is_err());
    }
    let output = tool
        .run(
            "plan",
            r#"{"steps":[{"op":"call","tool":"codemode"},{"op":"call","tool":"count"}]}"#,
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(output.is_error);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn native_plan_bounds_results_after_projection() {
    let host = Arc::new(FakeHost::default().tool(
        CodemodeToolInfo {
            output_schema: Some(json!({"type": "object"})),
            ..CodemodeToolInfo::new("large", "large test result", json!({"type": "object"}))
        },
        |_| NestedToolOutcome {
            structured_content: Some(json!({"keep": "small", "ignore": "x".repeat(1024 * 1024)})),
            ..text_outcome("unstructured")
        },
    ));
    let tool = CodemodeTool::new(host, Default::default());
    let options = CancellationToken::new();
    let rejected =
        tool.run("large", r#"{"steps":[{"op":"call","tool":"large"}]}"#, options.clone(), None).await.unwrap();
    assert!(rejected.is_error);
    assert!(result_text(&rejected).contains("Selected result exceeds 1 MiB"));
    let selected = tool
        .execute(
            "selected",
            json!({"steps":[{"op":"call","tool":"large","select":"/keep"}]}),
            options,
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!selected.is_error);
    assert_eq!(selected.content.last().and_then(|item| item.as_text()), Some("small"));
}

#[tokio::test]
async fn native_plan_cancels_the_active_call_and_does_not_start_the_next() {
    for timeout in [true, false] {
        let (entered, wait) = tokio::sync::oneshot::channel();
        let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
        let sandbox = CodemodeSandbox::new(SandboxOptions {
            tools: vec![
                SandboxFunction::new("wait", move |_, token| {
                    if let Some(entered) = entered.lock().unwrap().take() {
                        entered.send(token).unwrap();
                    }
                    pending()
                }),
                SandboxFunction::new("never", |_, _| async { panic!("ran after cancellation") }),
            ],
            ..SandboxOptions::default()
        })
        .unwrap();
        let cancel = CancellationToken::new();
        let source = json!({"timeout_ms": if timeout { 200 } else { 30_000 },
            "steps":[{"op":"call","tool":"wait"},{"op":"call","tool":"never"}]})
        .to_string();
        let options = ExecuteOptions { cancel: Some(cancel.clone()), ..Default::default() };
        let running = tokio::spawn(async move { sandbox.execute(&source, options).await.unwrap() });
        let nested = wait.await.unwrap();
        if !timeout {
            cancel.cancel();
        }
        let result = running.await.unwrap();
        assert!(nested.is_cancelled());
        assert_eq!(result.calls.len(), 1);
        assert_eq!(
            result.error().unwrap().kind,
            if timeout { CodemodeErrorKind::Timeout } else { CodemodeErrorKind::Aborted }
        );
    }
}
