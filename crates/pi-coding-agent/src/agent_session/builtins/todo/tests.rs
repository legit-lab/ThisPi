use std::path::Path;

use pi_ai::{ContentBlock, Message};
use serde_json::json;

use super::*;

fn run(manager: &mut SessionManager, args: Value) -> (String, Value, Option<Value>) {
    let (result, entry, _) = execute(manager, params::prepare(args)).unwrap();
    let text = result.content.iter().filter_map(ContentBlock::as_text).collect::<Vec<_>>().join("\n");
    assert!(!result.is_error, "marketplace reports action errors in `details.error`");
    (text, result.details.unwrap(), entry)
}

#[test]
fn task_updates_keep_marketplace_details_and_reject_invalid_batches_atomically() {
    let mut manager = SessionManager::in_memory(Path::new("."));
    let (_, error, entry) = run(
        &mut manager,
        json!({"action": "create", "tasks": [
            {"subject": "First"}, {"subject": "Second", "blockedBy": [1]}
        ]}),
    );
    assert!(error["error"].as_str().unwrap().contains("another item in this batch"));
    assert!(entry.is_none());
    assert_eq!(error["nextId"], 1);
    let (text, details, entry) = run(&mut manager, json!({"action": "create", "subject": "First"}));
    assert_eq!(text, "Created #1: First (pending)");
    assert_eq!(
        details,
        json!({
            "action": "create", "params": {"action": "create", "subject": "First"},
            "tasks": [{"id": 1, "subject": "First", "status": "pending"}], "nextId": 2
        })
    );
    let entry = entry.unwrap();
    assert_eq!(entry["customType"], STATE_ENTRY);
    assert_eq!(entry["data"], details);
    run(
        &mut manager,
        json!({"action": "create", "tasks": [
            {"subject": "Second", "blockedBy": [1], "owner": "Ada", "metadata": {"remove": true, "keep": 2}},
            {"subject": "Third"}
        ]}),
    );
    let (_, error, entry) = run(&mut manager, json!({"action": "update", "id": 1, "addBlockedBy": [2]}));
    assert_eq!(error["error"], "addBlockedBy would create a cycle in the blockedBy graph");
    assert!(entry.is_none());
    let (_, details, _) = run(
        &mut manager,
        json!({
            "action": "update", "id": 2, "status": "in_progress", "activeForm": "Working on Second",
            "metadata": {"remove": null, "add": true}, "removeBlockedBy": [1], "addBlockedBy": [3]
        }),
    );
    assert_eq!(
        details["tasks"][1],
        json!({
            "id": 2, "subject": "Second", "blockedBy": [3], "status": "in_progress", "owner": "Ada",
            "activeForm": "Working on Second", "metadata": {"keep": 2, "add": true}
        })
    );
    let (text, _, entry) = run(&mut manager, json!({"action": "get", "id": 3}));
    assert_eq!(text, "#3 [pending] Third\n  blocks: #2");
    assert!(entry.is_none());
    run(&mut manager, json!({"action": "delete", "id": 2}));
    let (text, _, _) = run(&mut manager, json!({"action": "list", "status": "deleted", "includeDeleted": true}));
    assert_eq!(text, "[deleted] #2 Second ⛓ #3");
    let (_, error, entry) = run(&mut manager, json!({"action": "update", "id": 2, "status": "pending"}));
    assert_eq!(error["error"], "illegal transition deleted → pending");
    assert!(entry.is_none());
}

#[test]
fn phase_and_order_actions_preserve_legacy_result_actions() {
    let mut manager = SessionManager::in_memory(Path::new("."));
    let (_, details, _) = run(&mut manager, json!({"action": "add_phase", "title": "Design", "goal": "Plan"}));
    assert_eq!(details["action"], "update");
    assert_eq!(details["params"]["action"], "add_phase");
    assert_eq!(details["nextPhaseId"], 2);
    run(&mut manager, json!({"action": "add_phase", "title": "Build", "position": 1}));
    run(
        &mut manager,
        json!({"action": "create", "phase": 1, "tasks": "[\"{\\\"subject\\\":\\\"A\\\"}\",{\"subject\":\"B\"}]"}),
    );
    let (_, details, _) = run(&mut manager, json!({"action": "update", "id": 2, "status": "in_progress"}));
    assert_eq!(details["phases"][1]["status"], "in_progress");
    let (text, details, _) = run(&mut manager, json!({"action": "move", "id": 2, "position": 1}));
    assert_eq!(text, "Moved #2 to position 1");
    assert_eq!(details["tasks"][0]["id"], 2);
    let (_, _, entry) = run(&mut manager, json!({"action": "move", "id": 2, "position": 1}));
    assert!(entry.is_none());
    let (text, details, _) =
        run(&mut manager, json!({"action": "update_phase", "phase": 1, "status": "completed", "position": 1}));
    assert_eq!(text, "Updated phase P1 (in_progress → completed)");
    assert_eq!(details["phases"][0]["id"], 1);
    let (_, details, _) = run(&mut manager, json!({"action": "set_goal", "phase": 1, "goal": ""}));
    assert!(details["phases"][0].get("goal").is_none());
    let (text, details, _) = run(&mut manager, json!({"action": "delete_phase", "phase": 1}));
    assert_eq!(text, "Deleted phase P1: Design (2 tasks moved to no phase)");
    assert!(details["tasks"][0].get("phase").is_none());
    let (_, details, _) = run(&mut manager, json!({"action": "clear"}));
    assert_eq!(details["nextId"], 1);
    assert!(details.get("phases").is_none());
}

#[test]
fn replay_prefers_valid_custom_entries_and_falls_back_to_legacy_results() {
    let temp = tempfile::tempdir().unwrap();
    let mut manager = SessionManager::create(temp.path(), Some(temp.path()));
    manager.append_message(&Message::user("Make a plan")).unwrap();
    let message: Message = serde_json::from_value(json!({
        "role": "toolResult", "toolName": "todo", "toolCallId": "call", "content": [], "isError": false,
        "timestamp": 1, "details": {"tasks": [{"id": 7, "subject": "Result", "status": "pending"}], "nextId": 8}
    }))
    .unwrap();
    let fork = manager.append_message(&message).unwrap();
    let legacy_entry = manager
        .append_custom_entry(
            STATE_ENTRY,
            Some(json!({
                "action": "update", "params": {}, "scope": "old-subagent",
                "tasks": [{"id": 9, "subject": "Snapshot", "status": "completed", "phase": 1}], "nextId": 10,
                "phases": [{"id": 1, "title": "Old phase", "status": "completed"}], "nextPhaseId": 2
            })),
        )
        .unwrap();
    manager.append_message(&message).unwrap();
    manager.append_custom_entry(STATE_ENTRY, Some(json!({"tasks": "malformed"}))).unwrap();
    let file = manager.file().unwrap();
    let mut resumed = SessionManager::open(file).unwrap();
    assert_eq!(TodoState::replay(&resumed).tasks[0].text, "Snapshot");
    resumed.branch(&fork).unwrap();
    assert_eq!(TodoState::replay(&resumed).tasks[0].text, "Result");
    let (_, result, _) = run(&mut resumed, json!({"action": "create", "subject": "Sibling"}));
    assert_eq!(result["tasks"][1]["id"], 8);
    resumed.branch(&legacy_entry).unwrap();
    assert_eq!(TodoState::replay(&resumed).tasks.len(), 1);
    assert_eq!(format::grouped(&TodoState::replay(&resumed)), "1/1 completed\n── Completed ──\n  ✓ #9 Snapshot");
}

#[cfg(not(feature = "compatibility"))]
#[tokio::test]
async fn native_todo_is_active_by_default_and_respects_resource_exclusion() {
    use std::sync::Arc;

    use pi_ai::auth::InMemoryCredentialStore;

    use crate::agent_session::{
        CreateAgentSessionOptions, CreateServicesOptions, ModelRuntime, ModelRuntimeOptions, ResourceOptions,
        ToolSource, create_agent_session, create_agent_session_services,
    };
    use crate::resources::brand::project_config_path;
    use crate::settings::SettingsManager;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let global = path.join("ext/todo.json");
    let project = project_config_path(path, "ext/todo.json");
    for (path, guidance) in [
        (global, json!({"promptSnippet": "Global", "promptGuidelines": ["Keep a plan"]})),
        (project, json!({"promptSnippet": "Project"})),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, json!({"guidance": guidance}).to_string()).unwrap();
    }
    let mut model = ModelRuntimeOptions::for_agent_dir(path);
    model.credentials = Arc::new(InMemoryCredentialStore::new(Default::default()));
    model.credential_env = Arc::new(|_: &str| None);
    let model_runtime = Arc::new(ModelRuntime::create(model).await);
    for extension_settings in [json!(["-builtin:mcp"]), json!(["-builtin:mcp", "-builtin:todo"])] {
        let enabled = extension_settings.as_array().unwrap().len() == 1;
        let services = create_agent_session_services(CreateServicesOptions {
            settings: Some(Arc::new(SettingsManager::in_memory(json!({"extensions": extension_settings})))),
            model_runtime: Some(Arc::clone(&model_runtime)),
            resources: ResourceOptions {
                no_context_files: true,
                no_skills: true,
                no_prompt_templates: true,
                no_themes: true,
                home: Some(path.join("home")),
                ..ResourceOptions::default()
            },
            ..CreateServicesOptions::new(path, path)
        })
        .await;
        let session = create_agent_session(CreateAgentSessionOptions::new(services, SessionManager::in_memory(path)))
            .await
            .unwrap()
            .session;
        assert_eq!(session.builtin_extension_enabled(NAME), enabled);
        assert_eq!(session.active_tool_names().iter().any(|name| name == NAME), enabled);
        if enabled {
            let tool = session.tool(NAME).unwrap();
            assert_eq!(tool.prompt_snippet(), Some("Project"));
            assert_eq!(tool.prompt_guidelines(), ["Keep a plan"]);
            let result = tool
                .execute(
                    "call",
                    json!({"action": "create", "subject": "Check"}),
                    CancellationToken::new(),
                    Arc::new(|_| {}),
                )
                .await
                .unwrap();
            assert_eq!(result.details.unwrap()["tasks"][0]["subject"], "Check");
            let items = session.todo_snapshot();
            assert_eq!((items[0].text.as_str(), items[0].status), ("Check", TodoStatus::Pending));
            assert_eq!(session.todo_list_text(), "1 pending\n── Pending ──\n  ○ #1 Check");
            let local = ToolSource::extension("example", "local");
            session.register_tool(TodoTool::load(&session, None), local);
            session.reload_tools(&[]);
            assert!(session.all_tools().iter().any(|tool| tool.name == NAME && tool.source == "local"));
            assert!(session.unregister_tool(NAME));
            session.reload_tools(&[]);
            assert!(session.all_tools().iter().any(|tool| tool.name == NAME && tool.source_path == "builtin:todo"));
        }
        session.dispose();
    }
}
