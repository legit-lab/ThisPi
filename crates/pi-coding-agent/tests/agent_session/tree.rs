//! Tree navigation, names, labels, stats, and export (upstream `agent-session-tree-navigation`
//! and `agent-session-stats` tests).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pi_ai::auth::{
    AuthInteraction, AuthResult, Credential, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, ResolvedAuth,
    UpdateFn,
};
use pi_ai::providers::faux::{FauxProvider, FauxResponse};
use pi_ai::{
    ApiProvider, AssistantMessageEventStream, Context, Message, Model, StreamOptions, ThinkingLevel,
    register_api_provider,
};
use pi_coding_agent::agent_session::{NavigateTreeOptions, ProviderAuth};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::agent_session::harness::{Harness, Options, harness, roles, text, wait_until};

/// Session entry ids of user messages, in order.
fn user_entry_ids(h: &Harness) -> Vec<String> {
    h.entries()
        .iter()
        .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_string())
        .collect()
}

async fn two_turns(extra: Vec<FauxResponse>) -> Harness {
    let mut responses = vec![FauxResponse::text("first answer"), FauxResponse::text("second answer")];
    responses.extend(extra);
    let h = harness(Options { responses, ..Options::default() }).await;
    h.session.prompt("first question", Vec::new()).await.unwrap();
    h.session.prompt("second question", Vec::new()).await.unwrap();
    h
}

#[tokio::test]
async fn navigates_to_a_user_message_and_returns_its_text() {
    let h = two_turns(Vec::new()).await;
    let second = user_entry_ids(&h)[1].clone();
    let result = h.session.navigate_tree(&second, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(result.editor_text.as_deref(), Some("second question"));
    assert!(!result.cancelled && result.summary_entry_id.is_none());
    assert_eq!(roles(&h.session.messages()), ["system", "user", "assistant"]);
    assert_eq!(h.requests().len(), 2, "no summary without summarize");

    let same = h.session.session_manager().leaf_id().unwrap().to_string();
    let noop = h.session.navigate_tree(&same, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(noop.editor_text, None);
    let missing = h.session.navigate_tree("nope", NavigateTreeOptions::default()).await.unwrap_err();
    assert_eq!(missing.to_string(), "Entry nope not found");
}

#[tokio::test]
async fn summarizes_the_abandoned_branch_with_custom_instructions() {
    let h = two_turns(vec![FauxResponse::text("## Branch\nWe discussed the second question.")]).await;
    let second = user_entry_ids(&h)[1].clone();
    let options = NavigateTreeOptions {
        summarize: true,
        custom_instructions: Some("Mention the answers".into()),
        label: Some("checkpoint".into()),
        ..NavigateTreeOptions::default()
    };
    let result = h.session.navigate_tree(&second, options).await.unwrap();
    let summary_id = result.summary_entry_id.clone().unwrap();
    let request = h.requests().pop().unwrap();
    let prompt = text(request.messages.last().unwrap());
    assert!(prompt.contains("Mention the answers"), "{prompt}");
    assert!(prompt.contains("[User]: second question"), "{prompt}");
    assert!(prompt.contains("[Assistant]: second answer"), "{prompt}");
    assert!(!prompt.contains("first answer"), "{prompt}");

    let entries = h.entries();
    let summary = entries.iter().find(|entry| entry["id"] == summary_id.as_str()).unwrap();
    assert_eq!(summary["type"], "branch_summary");
    assert!(summary["summary"].as_str().unwrap().contains("second question"));
    let labels: Vec<&Value> = entries.iter().filter(|entry| entry["type"] == "label").collect();
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0]["targetId"], summary_id.as_str());
    let messages = h.session.messages();
    assert!(matches!(messages.last(), Some(Message::Custom(custom)) if custom.role == "branchSummary"));
}

#[tokio::test]
async fn summarizing_the_first_prompt_moves_to_root_and_keeps_the_prompt_in_the_summary_input() {
    let h = harness(Options { responses: vec![FauxResponse::text("summary")], ..Default::default() }).await;
    let first = {
        let mut session = h.session.session_manager();
        session.reset_leaf();
        let first = session.append_message(&crate::common::user("first question")).unwrap();
        session.append_message(&crate::common::assistant("first answer")).unwrap();
        first
    };
    let options = NavigateTreeOptions { summarize: true, ..Default::default() };
    let result = h.session.navigate_tree(&first, options).await.unwrap();
    assert_eq!(result.editor_text.as_deref(), Some("first question"));
    let summary_id = result.summary_entry_id.unwrap();
    assert_eq!(h.session.session_manager().get_entry(&summary_id).unwrap().parent_id(), None);
    let request = h.requests().pop().unwrap();
    let prompt = text(request.messages.last().unwrap());
    assert!(prompt.contains("[User]: first question"), "{prompt}");
}

#[tokio::test]
async fn selecting_an_editable_current_leaf_reopens_it_for_editing() {
    let h = two_turns(Vec::new()).await;
    let previous = h.session.session_manager().leaf_id().unwrap().to_string();
    let custom = h
        .session
        .session_manager()
        .append_custom_message_entry("note", pi_ai::UserContent::Text("edit me".into()), Some(true), None)
        .unwrap();
    let result = h.session.navigate_tree(&custom, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(result.editor_text.as_deref(), Some("edit me"));
    assert_eq!(h.session.session_manager().leaf_id(), Some(previous.as_str()));
    let user = h
        .session
        .session_manager()
        .append_message(&Message::User(pi_ai::UserMessage {
            content: pi_ai::UserContent::Text("unsent".into()),
            timestamp: pi_ai::now_ms(),
        }))
        .unwrap();
    let result = h.session.navigate_tree(&user, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(result.editor_text.as_deref(), Some("unsent"));
    assert_eq!(h.session.session_manager().leaf_id(), Some(previous.as_str()));
}

#[tokio::test]
async fn tree_navigation_rejects_prompts_until_the_summary_is_cancelled() {
    let h = two_turns(vec![FauxResponse::Hang, FauxResponse::text("next answer")]).await;
    let first = user_entry_ids(&h)[0].clone();
    let session = h.session.clone();
    let navigation = tokio::spawn(async move {
        session.navigate_tree(&first, NavigateTreeOptions { summarize: true, ..Default::default() }).await
    });
    wait_until(|| h.requests().len() == 3).await;
    let error = h.session.prompt("must not run", Vec::new()).await.unwrap_err();
    assert!(error.to_string().contains("compaction is in progress"), "{error}");
    h.session.abort_branch_summary();
    assert!(navigation.await.unwrap().unwrap().aborted);
    assert_eq!(user_entry_ids(&h).len(), 2);
    h.session.prompt("after cancellation", Vec::new()).await.unwrap();
    assert_eq!(user_entry_ids(&h).len(), 3);
}

type AuthGate = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[derive(Default)]
struct BlockingAuthCheck(Mutex<Option<AuthGate>>);

#[async_trait]
impl ProviderAuth for BlockingAuthCheck {
    async fn check(&self, _stored: Option<&Credential>) -> bool {
        let gate = self.0.lock().unwrap().take();
        if let Some((started, release)) = gate {
            started.send(()).unwrap();
            release.await.unwrap();
        }
        false
    }

    async fn resolve(&self, _stored: Option<&Credential>) -> Result<Option<ResolvedAuth>, String> {
        Ok(None)
    }
}

#[tokio::test]
async fn tree_navigation_cannot_run_during_prompt_preflight() {
    let h = two_turns(Vec::new()).await;
    let target = user_entry_ids(&h)[0].clone();
    let runtime = h.session.model_runtime();
    let auth = Arc::new(BlockingAuthCheck::default());
    runtime.register_provider_auth("local", Some(auth.clone()));
    runtime.refresh_configured_providers().await;
    let (started, ready) = oneshot::channel();
    let (release, resume) = oneshot::channel();
    *auth.0.lock().unwrap() = Some((started, resume));
    let session = h.session.clone();
    let prompt = tokio::spawn(async move { session.prompt("checking auth", Vec::new()).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), ready).await.unwrap().unwrap();

    let error = h.session.navigate_tree(&target, NavigateTreeOptions::default()).await.unwrap_err();
    assert!(error.to_string().contains("Wait for the current response"), "{error}");

    release.send(()).unwrap();
    assert!(prompt.await.unwrap().is_err());
    let result = h.session.navigate_tree(&target, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(result.editor_text.as_deref(), Some("first question"));
}

#[tokio::test]
async fn names_labels_and_reports_stats() {
    let h = two_turns(Vec::new()).await;
    h.session.set_session_name("  Release prep ").unwrap();
    assert_eq!(h.session.session_name().as_deref(), Some("Release prep"));
    assert_eq!(h.events_of("session_info_changed"), [json!({"type": "session_info_changed", "name": "Release prep"})]);
    let first = user_entry_ids(&h)[0].clone();
    h.session.set_label(&first, Some("start")).unwrap();
    assert!(h.entries().iter().any(|entry| entry["type"] == "label" && entry["label"] == "start"));

    let report = h.session.session_stats().to_json();
    assert_eq!((report["userMessages"].clone(), report["assistantMessages"].clone()), (json!(2), json!(2)));
    assert!(report["tokens"]["input"].as_u64().unwrap() > 0);
    assert_eq!(report["sessionId"], h.session.session_id());
    let usage = h.session.context_usage().unwrap();
    assert_eq!(usage.context_window, 128_000);
    assert!(usage.tokens.unwrap() > 0);

    let path = h.session.export_to_html(Some(h.cwd.join("out.html").to_str().unwrap())).unwrap();
    assert_eq!(path, h.cwd.join("out.html"));
    assert!(std::fs::read_to_string(path).unwrap().contains("<html"));
    let forks = h.session.user_messages_for_forking();
    assert_eq!(forks.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>(), ["first question", "second question"]);
}

#[tokio::test]
async fn in_memory_sessions_cannot_export_html() {
    let h = harness(Options { persist: false, ..Options::default() }).await;
    let error = h.session.export_to_html(None).unwrap_err();
    assert_eq!(error.to_string(), "Cannot export in-memory session to HTML");
}

// pi-rust keeps the last context usage, which native extensions read with every event.
#[tokio::test]
async fn context_usage_follows_appended_entries_and_tree_navigation() {
    let h = harness(Options { responses: vec![FauxResponse::text("one")], ..Options::default() }).await;
    h.session.prompt("first question", Vec::new()).await.unwrap();
    let answer = h.session.session_manager().leaf_id().unwrap().to_string();
    let tokens = || h.session.context_usage().unwrap().tokens.unwrap();
    let before = tokens();
    assert_eq!(tokens(), before);
    let note = pi_ai::UserContent::Text("a note that adds to the context ".repeat(50));
    h.session.session_manager().append_custom_message_entry("note", note, Some(true), None).unwrap();
    let grown = tokens();
    assert!(grown > before, "{grown} > {before}");
    h.session.navigate_tree(&answer, NavigateTreeOptions::default()).await.unwrap();
    assert_eq!(tokens(), before, "the note left the branch");
}

// Upstream issue 11451: a resume restored the level of a change left on the abandoned branch.
#[tokio::test]
async fn prompts_after_tree_navigation_record_the_live_thinking_level() {
    let responses = ["one", "two", "three"].map(FauxResponse::text).to_vec();
    let settings = json!({"defaultThinkingLevel": "high"});
    let h = harness(Options { responses, settings, ..Options::default() }).await;
    h.session.prompt("first question", Vec::new()).await.unwrap();
    let first_answer = h.session.session_manager().leaf_id().unwrap().to_string();
    h.session.set_thinking_level(ThinkingLevel::Low, false);
    h.session.prompt("second question", Vec::new()).await.unwrap();
    h.session.navigate_tree(&first_answer, NavigateTreeOptions::default()).await.unwrap();
    let level = || h.session.session_manager().build_session_context().thinking_level;
    assert_eq!(level(), Some(ThinkingLevel::High), "the branch still names the old level");
    h.session.prompt("third question", Vec::new()).await.unwrap();
    assert_eq!(h.session.thinking_level(), ThinkingLevel::Low);
    assert_eq!(level(), Some(ThinkingLevel::Low));
    let changes = |h: &Harness| h.entries().iter().filter(|entry| entry["type"] == "thinking_level_change").count();
    let before = changes(&h);
    h.session.prompt("fourth question", Vec::new()).await.unwrap();
    assert_eq!(changes(&h), before, "an unchanged level is not recorded again");
}

/// Turns a stored credential into its access token and counts the conversions.
#[derive(Default)]
struct CountingOAuth {
    resolutions: AtomicUsize,
}

#[async_trait]
impl OAuthAuth for CountingOAuth {
    fn name(&self) -> &str {
        "Local account"
    }

    async fn login(
        &self,
        _interaction: &dyn AuthInteraction,
        _options: &LoginOptions,
        _cancel: CancellationToken,
    ) -> AuthResult<OAuthCredential> {
        unreachable!("the credential is stored")
    }

    async fn refresh(&self, _credential: &OAuthCredential, _cancel: CancellationToken) -> AuthResult<OAuthCredential> {
        unreachable!("the stored credential does not expire")
    }

    fn to_auth(&self, credential: &OAuthCredential) -> ModelAuth {
        self.resolutions.fetch_add(1, Ordering::SeqCst);
        ModelAuth { api_key: Some(credential.access.clone()), ..ModelAuth::default() }
    }
}

/// Records the API key of every request, then streams from the harness faux provider.
struct KeyRecorder {
    inner: Arc<FauxProvider>,
    keys: Mutex<Vec<Option<String>>>,
}

impl ApiProvider for KeyRecorder {
    fn stream(&self, model: &Model, context: &Context, options: StreamOptions) -> AssistantMessageEventStream {
        self.keys.lock().unwrap().push(options.api_key.clone());
        self.inner.stream(model, context, options)
    }
}

// Upstream issue 11520: SDK summaries resolve stored OAuth through the session runtime, not as
// an explicit API key that would select the provider's API-key method.
#[tokio::test]
async fn branch_summaries_resolve_stored_oauth_through_the_session_runtime() {
    let oauth = OAuthCredential {
        refresh: "oauth-refresh".into(),
        access: "oauth-access".into(),
        expires: i64::MAX,
        extra: Default::default(),
    };
    let responses = ["first answer", "second answer", "## Branch\nSummary."].map(FauxResponse::text).to_vec();
    let h = harness(Options { responses, ..Options::default() }).await;
    let runtime = h.session.model_runtime();
    let flow = Arc::new(CountingOAuth::default());
    runtime.register_extension_oauth("local", Some(flow.clone()));
    let stored = Credential::OAuth(oauth);
    let store: UpdateFn = Box::new(move |_| Box::pin(async move { Ok(Some(stored)) }));
    runtime.credential_store().update("local", store).await.unwrap();
    runtime.refresh_configured_providers().await;
    assert!(runtime.is_using_oauth("local").await);
    let recorder = Arc::new(KeyRecorder { inner: h.provider.clone(), keys: Mutex::default() });
    register_api_provider(h.session.model().unwrap().api, recorder.clone());

    h.session.prompt("first question", Vec::new()).await.unwrap();
    h.session.prompt("second question", Vec::new()).await.unwrap();
    let before = flow.resolutions.load(Ordering::SeqCst);
    let second = user_entry_ids(&h)[1].clone();
    let options = NavigateTreeOptions { summarize: true, ..NavigateTreeOptions::default() };
    let result = h.session.navigate_tree(&second, options).await.unwrap();

    assert!(result.summary_entry_id.is_some());
    assert_eq!(h.requests().len(), 3, "two prompts and one branch summary");
    let keys = recorder.keys.lock().unwrap().clone();
    assert_eq!(keys, vec![Some("oauth-access".to_string()); 3], "never the models.json test-key");
    assert_eq!(flow.resolutions.load(Ordering::SeqCst), before + 1, "the summary resolved the stored OAuth once");
}
