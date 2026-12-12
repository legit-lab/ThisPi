use super::*;
use tokio_util::sync::CancellationToken;

async fn coordinator_session(
    root: &Path,
    api: &str,
    provider: Arc<FauxProvider>,
    persisted: bool,
) -> Arc<pi_coding_agent::agent_session::AgentSession> {
    register_api_provider(api, provider);
    let services = services_for_api(root, json!({"defaultProvider":"local", "defaultModel":"tiny"}), api).await;
    let manager = if persisted {
        SessionManager::create_with(&services.cwd, Some(&root.join("sessions")), Default::default()).unwrap()
    } else {
        SessionManager::in_memory(&services.cwd)
    };
    let mut options = CreateAgentSessionOptions::new(services, manager);
    options.tools =
        Some(["read", "write", "swarm", "post_message", "read_board", "swarm_wait"].map(str::to_owned).to_vec());
    create_agent_session(options).await.unwrap().session
}

#[tokio::test]
async fn swarm_stays_dormant_until_explicit_slash_swarm() {
    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([FauxResponse::text("plain answer")]);
    let session = coordinator_session(root.path(), "faux-swarm-dormant", provider, false).await;

    let active = session.active_tool_names();
    assert!(!active.iter().any(|name| name == "swarm"), "{active:?}");
    assert!(!active.iter().any(|name| name == "post_message"), "{active:?}");
    assert!(!active.iter().any(|name| name == "read_board"), "{active:?}");
    assert!(!active.iter().any(|name| name == "swarm_wait"), "{active:?}");
    assert!(!session.system_prompt().contains("swarm_wait"));
    assert!(!session.swarm_snapshot().active);

    // Explicit `/swarm <task>` activates coordinator prompt and registers board tools.
    session.prompt("/swarm build the parser module", Vec::new()).await.unwrap();
    let active_after = session.active_tool_names();
    for tool in ["swarm", "post_message", "read_board", "swarm_wait"] {
        assert!(active_after.iter().any(|name| name == tool), "missing {tool} in {active_after:?}");
    }
    assert!(session.swarm_snapshot().active);
    assert!(session.system_prompt().contains("<swarm_coordinator>"));
    assert!(session.swarm_stop_all_text().contains("No live"));
    assert!(!session.system_prompt().contains("<swarm_coordinator>"));
    assert!(!session.active_tool_names().iter().any(|name| name == "swarm"));
    session.dispose();
}

#[tokio::test]
async fn swarm_runs_in_process_workers_shared_board_wakeups_channels_and_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([
        FauxResponse::text("Parent conversation saved"),
        FauxResponse::tool_calls(&[
            ("w1-post", "post_message", json!({"text": "[done] parser slice ready"})),
            ("w1-wait", "swarm_wait", json!({"since": 2, "mentions_only": true})),
        ]),
        FauxResponse::tool_calls(&[
            ("w1-post-2", "post_message", json!({"text": "[done] follow-up verified"})),
            ("w1-wait-2", "swarm_wait", json!({"since": 4, "mentions_only": true})),
        ]),
    ]);
    let coord = coordinator_session(root.path(), "faux-swarm-e2e", provider.clone(), true).await;
    coord.prompt("Save the coordinator conversation", Vec::new()).await.unwrap();
    let _ = coord.prepare_swarm_prompt("fix parser");

    let swarm_tool = coord.tool("swarm").unwrap();
    let post_tool = coord.tool("post_message").unwrap();
    let read_tool = coord.tool("read_board").unwrap();

    // 1. Set title and create a channel
    let title_res = swarm_tool
        .execute(
            "t1",
            json!({"action": "title", "title": "parser rewrite"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!title_res.is_error, "{title_res:?}");

    let ch_res = swarm_tool
        .execute(
            "ch1",
            json!({"action": "channel", "op": "create", "channel": "parser", "topic": "AST and lexer"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!ch_res.is_error, "{ch_res:?}");

    // 2. Add worker `parser` in `#parser` channel
    let add_res = swarm_tool
        .execute(
            "a1",
            json!({
                "action": "add",
                "name": "parser",
                "brief": "Fix parser and post @coordinator [done]",
                "channels": ["parser"]
            }),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!add_res.is_error, "{add_res:?}");

    // The worker must park without an extra model request.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if coord
                .swarm_member("parser")
                .is_some_and(|m| m.state == pi_coding_agent::agent_session::MemberState::Waiting)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parser worker should return to waiting after swarm_wait");
    assert_eq!(provider.requests().len(), 2);

    // 4. Wake the warm `waiting` worker by @name (reusing its session)
    let follow_res = post_tool
        .execute("p1", json!({"text": "@parser please verify edge case"}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!follow_res.is_error, "{follow_res:?}");

    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord.swarm_snapshot().recent_messages.iter().any(|m| m.text.contains("follow-up verified")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // 5. Read board and verify persisted board.jsonl + members.json
    let board_res = read_tool
        .execute("r1", json!({"since": 0, "channel": "*"}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!board_res.is_error, "{board_res:?}");
    let messages = &board_res.details.unwrap()["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 5);

    let swarm_dir = root.path().join("sessions").join("swarm").join(coord.session_id());
    assert!(swarm_dir.join("board.jsonl").is_file());
    assert!(swarm_dir.join("members.json").is_file());

    // 6. Verify worker received `<swarm_worker>` prompt in its LLM requests
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].system_prompt.as_deref().unwrap().contains("<swarm_worker>"));
    assert!(requests[1].system_prompt.as_deref().unwrap().contains("You are parser, one agent in a swarm"));

    // 7. Kill worker cleanly and confirm state becomes Killed
    let kill_res = swarm_tool
        .execute("k1", json!({"action": "kill", "name": "parser"}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!kill_res.is_error, "{kill_res:?}");
    assert_eq!(coord.swarm_member("parser").unwrap().state, pi_coding_agent::agent_session::MemberState::Killed);

    // Reusing killed name must be refused
    let reuse = swarm_tool
        .execute(
            "a2",
            json!({"action": "add", "name": "parser", "brief": "duplicate"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(reuse.is_error, "killed names must not be reusable");

    let saved_file = coord.session_file().unwrap();
    let services = coord.services().clone();
    coord.dispose();
    let restored =
        create_agent_session(CreateAgentSessionOptions::new(services, SessionManager::open(&saved_file).unwrap()))
            .await
            .unwrap()
            .session;
    assert_eq!(restored.swarm_snapshot().head, 5);
    assert_eq!(restored.swarm_member("parser").unwrap().state, pi_coding_agent::agent_session::MemberState::Killed);
    assert!(!restored.active_tool_names().iter().any(|name| name == "swarm"));
    restored.dispose();
}

#[tokio::test]
async fn swarm_resumes_saved_worker_on_a_direct_mention() {
    use pi_coding_agent::agent_session::MemberState;

    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([
        FauxResponse::text("Coordinator saved"),
        FauxResponse::text("Worker has already read the fixture"),
        FauxResponse::text("Coordinator reactivated"),
        FauxResponse::text("Worker resumed with its context"),
    ]);
    let coord = coordinator_session(root.path(), "faux-swarm-resume", provider.clone(), true).await;
    coord.prompt("Initial coordinator turn", Vec::new()).await.unwrap();
    coord.prepare_swarm_prompt("Start a worker").unwrap();
    let added = coord
        .tool("swarm")
        .unwrap()
        .execute(
            "initial-worker",
            json!({"action": "add", "name": "parser", "brief": "Read the fixture"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!added.is_error, "{added:?}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord.swarm_member("parser").is_some_and(|worker| worker.state == MemberState::Waiting) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let file = coord.session_file().unwrap();
    let services = coord.services().clone();
    coord.dispose();
    let resumed = create_agent_session(CreateAgentSessionOptions::new(services, SessionManager::open(&file).unwrap()))
        .await
        .unwrap()
        .session;
    assert_eq!(resumed.swarm_member("parser").unwrap().state, MemberState::Stopped);
    resumed.prompt("/swarm Continue the saved task", Vec::new()).await.unwrap();
    let posted = resumed
        .tool("post_message")
        .unwrap()
        .execute("wake", json!({"text":"@parser verify the fixture again"}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!posted.is_error, "{posted:?}");
    let member = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let member = resumed.swarm_member("parser").unwrap();
            assert!(member.error.is_none(), "{member:?}");
            if member.state == MemberState::Waiting {
                break member;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(member.output.as_deref(), Some("Worker resumed with its context"));
    assert!(
        format!("{:?}", provider.requests().last().unwrap().messages).contains("Worker has already read the fixture")
    );
    resumed.dispose();
}

#[tokio::test]
async fn swarm_narrator_updates_view_json_and_absorbs_feedback() {
    use pi_coding_agent::agent_session::MemberState;

    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([
        FauxResponse::tool_calls(&[
            (
                "ov-1",
                "update_overview",
                json!({
                    "as_of_seq": 1,
                    "headline": "Swarm started; parser slice active.",
                    "phase": {"label": "Execution", "index": 2, "total": 3},
                    "workstreams": [{
                        "id": "ws-parser",
                        "title": "Parser",
                        "owners": ["parser"],
                        "state": "active",
                        "note": "Working on AST",
                        "refs": [{"seq": 1}]
                    }],
                    "preference": "Always list risks first"
                }),
            ),
            ("n-wait", "swarm_wait", json!({"since": 1, "mentions_only": false})),
        ]),
        FauxResponse::tool_calls(&[
            (
                "ov-2",
                "update_overview",
                json!({
                    "as_of_seq": 2,
                    "headline": "Swarm updated after user feedback.",
                    "feedback_ack": {"through_seq": 2, "text": "Listed risks first."}
                }),
            ),
            ("n-wait-2", "swarm_wait", json!({"since": 2, "mentions_only": false})),
        ]),
    ]);
    let coord = coordinator_session(root.path(), "faux-swarm-narrator", provider.clone(), true).await;
    coord.prepare_swarm_prompt("Track progress with narrator").unwrap();

    let added = coord
        .tool("swarm")
        .unwrap()
        .execute(
            "add-narrator",
            json!({"action": "add", "name": "narrator", "brief": "Keep Overview current."}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!added.is_error, "{added:?}");

    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord.swarm_member("narrator").is_some_and(|m| m.state == MemberState::Waiting)
            || coord
                .swarm_snapshot()
                .overview
                .as_ref()
                .is_none_or(|v| v.headline != "Swarm started; parser slice active.")
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    let swarm_dir = root.path().join("sessions").join("swarm").join(coord.session_id());
    assert!(swarm_dir.join("view.json").is_file());
    assert!(std::fs::read_to_string(swarm_dir.join("prefs.md")).unwrap().contains("Always list risks first"));

    // Narrator must have `<swarm_narrator>` prompt and no `post_message` tool.
    let first_req = &provider.requests()[0];
    assert!(first_req.system_prompt.as_deref().unwrap().contains("<swarm_narrator>"));
    assert!(first_req.tools.iter().any(|t| t.name == "update_overview"));
    assert!(!first_req.tools.iter().any(|t| t.name == "post_message"));

    // User feedback wakes narrator and updates feedback_ack.
    let fb = coord.swarm_feedback_text("Put risks at the top");
    assert!(fb.contains("Recorded Swarm feedback"), "{fb}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord
            .swarm_snapshot()
            .overview
            .as_ref()
            .is_some_and(|v| v.feedback_ack.as_ref().is_some_and(|ack| ack.text.contains("Listed risks")))
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    assert!(coord.swarm_overview_text().contains("Swarm updated after user feedback."));
    coord.dispose();
}

#[tokio::test]
async fn swarm_quota_exhaustion_blocks_model_posts_warning_and_recovers_on_switch() {
    use pi_coding_agent::agent_session::MemberState;

    let root = tempfile::tempdir().unwrap();
    let api = "faux-swarm-quota";
    let provider = FauxProvider::new([
        FauxResponse::Error("HTTP 429 Too Many Requests: quota exceeded, retry after 120s".into()),
        FauxResponse::text("Coordinator noticed [quota] warning"),
        FauxResponse::tool_calls(&[
            ("q-post", "post_message", json!({"text": "@coordinator [done] recovered on backup model"})),
            ("q-wait", "swarm_wait", json!({"since": 3, "mentions_only": true})),
        ]),
        FauxResponse::text("Coordinator received recovery post"),
    ]);
    register_api_provider(api, provider.clone());
    let cwd = root.path().join("work");
    let agent_dir = root.path().join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let models = json!({"providers": {"local": {
        "baseUrl": "http://unused", "api": api, "apiKey": "test-key",
        "models": [
            {"id": "tiny", "contextWindow": 128000, "maxTokens": 4000},
            {"id": "backup", "contextWindow": 128000, "maxTokens": 4000}
        ]
    }}});
    std::fs::write(agent_dir.join("models.json"), models.to_string()).unwrap();
    let services = create_agent_session_services(CreateServicesOptions {
        settings: Some(Arc::new(SettingsManager::in_memory(json!({"defaultProvider":"local", "defaultModel":"tiny"})))),
        credentials: Some(Arc::new(InMemoryCredentialStore::new(Default::default()))),
        credential_env: Some(offline_guard::credential_free_env()),
        resources: ResourceOptions {
            no_context_files: true,
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            home: Some(root.path().join("home")),
            ..ResourceOptions::default()
        },
        ..CreateServicesOptions::new(&cwd, &agent_dir)
    })
    .await;
    let mut options = CreateAgentSessionOptions::new(services, SessionManager::in_memory(&root.path().join("work")));
    options.tools = Some(["read", "swarm", "post_message", "read_board", "swarm_wait"].map(str::to_owned).to_vec());
    let coord = create_agent_session(options).await.unwrap().session;
    coord.prepare_swarm_prompt("Handle quota exhaustion").unwrap();

    let swarm_tool = coord.tool("swarm").unwrap();
    let added = swarm_tool
        .execute(
            "add-q",
            json!({"action": "add", "name": "worker", "brief": "Run task"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!added.is_error, "{added:?}");

    // Wait for worker to error on quota and park in Waiting with a [quota] board notice.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord.swarm_member("worker").is_some_and(|m| m.state == MemberState::Waiting && m.error.is_some())
            || !coord.swarm_snapshot().recent_messages.iter().any(|m| m.text.contains("[quota]"))
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    coord.wait_for_idle().await;
    let worker_requests_before_switch = provider
        .requests()
        .iter()
        .filter(|req| req.system_prompt.as_deref().is_some_and(|s| s.contains("You are worker, one agent in a swarm")))
        .count();
    assert_eq!(worker_requests_before_switch, 1, "worker must not auto-restart on quota error");

    // `models` reports quota_remaining=0% and exhausted=true for local/tiny.
    let listed = swarm_tool
        .execute("m1", json!({"action": "models", "all": true}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!listed.is_error, "{listed:?}");
    let models_json = listed.details.unwrap()["models"].as_array().unwrap().clone();
    let tiny = models_json.iter().find(|m| m["id"] == "local/tiny").unwrap();
    assert_eq!(tiny["exhausted"], true);
    assert_eq!(tiny["quota_remaining"], "0%");

    // Adding another worker on the exhausted model is refused.
    let blocked_add = swarm_tool
        .execute(
            "add-blocked",
            json!({"action": "add", "name": "second", "brief": "Should fail", "model": "local/tiny"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(blocked_add.is_error, "exhausted model must be refused on add");

    // Switching worker to local/backup clears error and resumes it.
    let switched = swarm_tool
        .execute(
            "sw-1",
            json!({"action": "model", "name": "worker", "model": "local/backup"}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!switched.is_error, "{switched:?}");

    tokio::time::timeout(Duration::from_secs(5), async {
        while !coord.swarm_snapshot().recent_messages.iter().any(|m| m.text.contains("recovered on backup model")) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(coord.swarm_member("worker").unwrap().model, "local/backup");
    coord.dispose();
}

#[tokio::test]
async fn swarm_monitor_runs_locally_without_llm_turns() {
    use pi_coding_agent::agent_session::MemberState;

    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([]);
    let coord = coordinator_session(root.path(), "faux-swarm-monitor", provider.clone(), false).await;
    coord.prepare_swarm_prompt("Monitor swarm").unwrap();

    let swarm_tool = coord.tool("swarm").unwrap();
    let added = swarm_tool
        .execute(
            "add-mon",
            json!({"action": "add", "name": "monitor", "brief": "Watch for stalls."}),
            CancellationToken::new(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    assert!(!added.is_error, "{added:?}");
    let monitor = coord.swarm_member("monitor").unwrap();
    assert_eq!(monitor.state, MemberState::Waiting);
    assert!(coord.swarm_status_text().contains("channels=*"), "{}", coord.swarm_status_text());
    assert_eq!(provider.requests().len(), 0, "local monitor must consume zero LLM requests on startup");

    let killed = swarm_tool
        .execute("kill-mon", json!({"action": "kill", "name": "monitor"}), CancellationToken::new(), Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(!killed.is_error, "{killed:?}");
    assert_eq!(coord.swarm_member("monitor").unwrap().state, MemberState::Killed);
    coord.dispose();
}
