use super::*;
use pi_ai::ThinkingLevel;
use pi_coding_agent::agent_session::{CompactV2SlashCommand, parse_compact_v2_slash};
use pi_coding_agent::settings::CompactV2Thinking;

async fn compact_v2_session(
    root: &Path,
    api: &str,
    provider: Arc<FauxProvider>,
    settings_json: Value,
) -> Arc<pi_coding_agent::agent_session::AgentSession> {
    register_api_provider(api, provider);
    let cwd = root.join("work");
    let agent_dir = root.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let models = json!({"providers": {"local": {
        "baseUrl": "http://unused", "api": api, "apiKey": "test-key",
        "models": [{"id": "tiny", "reasoning": true, "contextWindow": 128000, "maxTokens": 8000}]
    }}});
    std::fs::write(agent_dir.join("models.json"), models.to_string()).unwrap();
    let services = create_agent_session_services(CreateServicesOptions {
        settings: Some(Arc::new(SettingsManager::in_memory(settings_json))),
        credentials: Some(Arc::new(InMemoryCredentialStore::new(Default::default()))),
        credential_env: Some(offline_guard::credential_free_env()),
        resources: ResourceOptions {
            no_context_files: true,
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            home: Some(root.join("home")),
            ..ResourceOptions::default()
        },
        ..CreateServicesOptions::new(&cwd, &agent_dir)
    })
    .await;
    let mut options = CreateAgentSessionOptions::new(services, SessionManager::in_memory(&cwd));
    options.tools = Some(vec!["read".into()]);
    create_agent_session(options).await.unwrap().session
}

#[tokio::test]
async fn compact_v2_preserves_prefix_cache_uses_low_thinking_and_writes_standard_entry() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("work")).unwrap();
    std::fs::write(root.path().join("work/notes.txt"), "important architecture note").unwrap();

    let provider = FauxProvider::new([
        FauxResponse::tool_call("r1", "read", json!({"path": "notes.txt"})),
        FauxResponse::text("Read notes.txt successfully."),
        FauxResponse::text("Continuing implementation of parser module."),
        FauxResponse::text(
            "## Objective\n- Build parser module\n\n## Work State\n### Completed\n- Inspected notes.txt\n### Active\n- Implement parser\n### Blocked\n- (none)\n\n## Next Move\n1. Add parser tests",
        ),
    ]);
    let session = compact_v2_session(
        root.path(),
        "faux-compactv2-cache",
        provider.clone(),
        json!({"defaultProvider": "local", "defaultModel": "tiny", "defaultThinkingLevel": "high"}),
    )
    .await;

    assert_eq!(session.thinking_level(), ThinkingLevel::High);
    assert_eq!(session.settings().compact_v2_settings().thinking, CompactV2Thinking::Low);

    session.prompt("Inspect notes.txt first", Vec::new()).await.unwrap();
    session.prompt("Now plan the parser module", Vec::new()).await.unwrap();

    // Keep 0 recent tokens so the small test session has messages to compact.
    let kept = session.apply_compact_v2_command(&parse_compact_v2_slash("/compactv2 keep 0").unwrap()).unwrap();
    assert!(kept.contains("keepRecentTokens set to 0"), "{kept}");

    let result = session.compact_v2(Some("preserve parser notes")).await.unwrap();
    assert!(result.summary.contains("## Objective"), "{}", result.summary);
    assert!(result.summary.contains("<read-files>"), "file tracking must be preserved: {}", result.summary);
    assert!(result.summary.contains("notes.txt"), "{}", result.summary);

    // Compaction request must keep the original conversation prefix (more than 1 message, not flattened).
    let requests = provider.requests();
    let compact_req = requests.last().unwrap();
    assert!(compact_req.messages.len() >= 4, "expected intact prefix messages, got {}", compact_req.messages.len());
    let last_user = format!("{:?}", compact_req.messages.last().unwrap());
    assert!(last_user.contains("preserve parser notes"), "{last_user}");
    assert!(last_user.contains("## Objective"), "{last_user}");

    // Standard Pi compaction entry must be persisted on the session branch.
    let leaf = session.session_manager().leaf_entry().cloned().unwrap();
    assert!(leaf.compaction().is_some(), "leaf entry must be a standard compaction entry");
    session.dispose();
}

#[tokio::test]
async fn compact_v2_nudges_once_when_template_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([
        FauxResponse::text("First reply"),
        FauxResponse::text("Here is a plain paragraph with no headings at all."),
        FauxResponse::text("## Objective\n- Recovered via nudge\n\n## Next Move\n1. Continue"),
    ]);
    let session = compact_v2_session(
        root.path(),
        "faux-compactv2-nudge",
        provider.clone(),
        json!({"defaultProvider": "local", "defaultModel": "tiny", "compactV2": {"keepRecentTokens": 0}}),
    )
    .await;

    session.prompt("Do some work", Vec::new()).await.unwrap();
    let result = session.compact_v2(None).await.unwrap();
    assert!(result.summary.contains("Recovered via nudge"), "{}", result.summary);
    assert_eq!(provider.requests().len(), 3, "expected 1 turn + 1 initial summary + 1 nudge");
    session.dispose();
}

#[tokio::test]
async fn compact_v2_falls_back_to_progressive_flatten_on_overflow() {
    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([
        FauxResponse::text("First reply"),
        FauxResponse::Error("prompt is too long: maximum context length exceeded".into()),
        FauxResponse::text("## Objective\n- Succeeded after progressive flatten\n\n## Next Move\n1. Keep going"),
    ]);
    let session = compact_v2_session(
        root.path(),
        "faux-compactv2-overflow",
        provider.clone(),
        json!({"defaultProvider": "local", "defaultModel": "tiny", "compactV2": {"keepRecentTokens": 0}}),
    )
    .await;

    session.prompt("Long conversation turn", Vec::new()).await.unwrap();
    let result = session.compact_v2(None).await.unwrap();
    assert!(result.summary.contains("Succeeded after progressive flatten"), "{}", result.summary);
    assert_eq!(provider.requests().len(), 3, "expected retry via flattened transcript after overflow");
    session.dispose();
}

#[tokio::test]
async fn compact_v2_settings_and_auto_override_work_independently_of_native_auto_compact() {
    let root = tempfile::tempdir().unwrap();
    let provider = FauxProvider::new([]);
    let session = compact_v2_session(
        root.path(),
        "faux-compactv2-settings",
        provider,
        json!({"defaultProvider": "local", "defaultModel": "tiny", "compaction": {"enabled": false}}),
    )
    .await;

    assert!(session.builtin_extension_enabled("compactv2"));
    assert!(!session.auto_compaction_enabled());
    assert!(!session.should_use_compact_v2_auto());

    let msg = session.apply_compact_v2_command(&CompactV2SlashCommand::SetAuto(true)).unwrap();
    assert!(msg.contains("enabled"), "{msg}");
    assert!(session.should_use_compact_v2_auto());

    let msg = session.apply_compact_v2_command(&CompactV2SlashCommand::SetThinking("minimal".into())).unwrap();
    assert!(msg.contains("minimal"), "{msg}");
    assert_eq!(session.settings().compact_v2_settings().thinking, CompactV2Thinking::Minimal);

    let status = session.compact_v2_status_text();
    assert!(status.contains("auto:       on"), "{status}");
    assert!(status.contains("thinking:   minimal"), "{status}");

    let reset = session.apply_compact_v2_command(&CompactV2SlashCommand::Reset).unwrap();
    assert!(reset.contains("thinking=low"), "{reset}");
    assert_eq!(session.settings().compact_v2_settings().thinking, CompactV2Thinking::Low);
    assert!(!session.should_use_compact_v2_auto());
    session.dispose();
}
