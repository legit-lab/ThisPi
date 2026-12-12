use super::*;

impl SwarmRuntime {
    pub(super) fn spawn_worker_task(
        self: &Arc<Self>,
        name: String,
        initial_prompt: String,
        child: Arc<AgentSession>,
        cancel: CancellationToken,
        wake: Arc<Notify>,
        wake_override: Arc<Mutex<Option<String>>>,
    ) {
        let rt = Arc::clone(self);
        let mut changes = self.board_changed.subscribe();
        tokio::spawn(async move {
            let obs_rt = Arc::clone(&rt);
            let obs_name = name.to_owned();
            let sub_id = child.subscribe(move |event| match event {
                AgentSessionEvent::Agent(AgentEvent::ToolExecutionStart { tool_name, args, .. }) => {
                    let summary = summarize_tool_call(tool_name, args);
                    lock(&obs_rt.board).push_step(&obs_name, tool_name, summary);
                    obs_rt.notify_ui();
                }
                AgentSessionEvent::Agent(AgentEvent::ToolExecutionEnd { tool_name, is_error, duration_ms, .. }) => {
                    let status = if *is_error { SwarmStepStatus::Error } else { SwarmStepStatus::Ok };
                    lock(&obs_rt.board).finish_step(&obs_name, tool_name, status, *duration_ms);
                    obs_rt.notify_ui();
                }
                AgentSessionEvent::Agent(AgentEvent::TurnEnd { message: Message::Assistant(assistant), .. }) => {
                    let text = assistant.text();
                    if !text.trim().is_empty() {
                        let preview = truncate_chars(text.trim(), MAX_PREVIEW_CHARS);
                        if let Some(entry) = lock(&obs_rt.board).members.get_mut(&obs_name) {
                            entry.output = Some(preview);
                        }
                        obs_rt.notify_ui();
                    }
                }
                _ => {}
            });

            let mut next_prompt: Option<String> = Some(initial_prompt);

            loop {
                if cancel.is_cancelled() || rt.disposed.load(Ordering::Acquire) {
                    break;
                }
                if let Some(prompt_text) = next_prompt.take() {
                    let permit = tokio::select! {
                        biased;
                        () = cancel.cancelled() => break,
                        res = rt.slots.acquire() => match res {
                            Ok(permit) => permit,
                            Err(_) => break,
                        }
                    };
                    {
                        let mut board = lock(&rt.board);
                        if let Some(entry) = board.members.get_mut(&name) {
                            if entry.state == MemberState::Killed {
                                break;
                            }
                            entry.state = MemberState::Working;
                            entry.current_action = Some("Thinking…".into());
                            entry.error = None;
                        }
                        board.persist_members();
                    }
                    rt.notify_ui();

                    let outcome = run_worker_turn(&child, &prompt_text, &cancel).await;
                    drop(permit);

                    let usage = child.session_manager().entries().iter().filter_map(entry_usage).fold(
                        None,
                        |acc, (_, next)| {
                            Some(match acc {
                                Some(prev) => combine_usage(&prev, next),
                                None => *next,
                            })
                        },
                    );
                    let mut quota_error: Option<(String, String)> = None;
                    {
                        let mut board = lock(&rt.board);
                        if let Some(entry) = board.members.get_mut(&name) {
                            entry.usage = usage;
                            if entry.state == MemberState::Working {
                                entry.state = MemberState::Waiting;
                                entry.current_action = None;
                                if entry.wake_mode == WakeMode::Working {
                                    entry.wake_mode =
                                        if is_narrator_name(&name) { WakeMode::Anything } else { WakeMode::Mentions };
                                }
                                match outcome {
                                    Ok(text) => {
                                        if !text.trim().is_empty() {
                                            entry.output = Some(truncate_chars(text.trim(), MAX_PREVIEW_CHARS));
                                        }
                                    }
                                    Err(err) => {
                                        quota_error = Some((entry.model.to_owned(), err.to_owned()));
                                        entry.error = Some(err);
                                    }
                                }
                            }
                        }
                        board.persist_members();
                    }
                    if let Some((model_id, err)) = quota_error {
                        rt.record_worker_quota_hit(&name, &model_id, &err);
                    }
                    rt.notify_ui();
                }

                // Check for pending override (e.g. model switch) or new wake messages before sleeping.
                if let Some(override_msg) = lock(&wake_override).take() {
                    next_prompt = Some(override_msg);
                    continue;
                }
                let wake_prompt = {
                    let mut board = lock(&rt.board);
                    let Some(entry) = board.members.get(&name) else { break };
                    if entry.state == MemberState::Killed {
                        break;
                    }
                    let since = entry.wait_since.max(entry.last_read_seq);
                    let mode = entry.wake_mode;
                    let pending = board.pending_wake_messages(&name, since, mode);
                    if let Some(latest) = pending.last() {
                        let latest_seq = latest.seq;
                        let from = &latest.agent;
                        let seqs: Vec<String> = pending.iter().map(|m| format!("#{}", m.seq)).collect();
                        if let Some(entry) = board.members.get_mut(&name) {
                            entry.wait_since = latest_seq;
                        }
                        Some(format!(
                            "[swarm] new board message {} from @{}. Call read_board(since: {}) to read and respond.",
                            seqs.join(", "),
                            from,
                            since
                        ))
                    } else {
                        None
                    }
                };
                if let Some(prompt) = wake_prompt {
                    next_prompt = Some(prompt);
                    continue;
                }

                // Sleep at zero token cost until cancelled or a board event arrives.
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    () = wake.notified() => {}
                    _ = changes.changed() => {}
                }
            }

            child.unsubscribe(sub_id);
        });
    }
}

async fn run_worker_turn(
    session: &AgentSession,
    prompt_text: &str,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let prompt = session.prompt_with(
        prompt_text,
        PromptOptions {
            expand_prompt_templates: false,
            abort_epoch: Some(session.abort_epoch()),
            ..PromptOptions::default()
        },
    );
    tokio::pin!(prompt);
    let stopped = tokio::select! {
        biased;
        () = cancel.cancelled() => Some("Cancelled"),
        () = tokio::time::sleep(WORKER_TURN_TIMEOUT) => Some("Timed out"),
        outcome = &mut prompt => match outcome {
            Ok(PromptDisposition::Started) => None,
            Ok(_) => return Err("Worker turn did not start".into()),
            Err(err) => return Err(err.to_string()),
        },
    };
    if let Some(reason) = stopped {
        session.request_abort();
        if tokio::time::timeout(ABORT_GRACE, &mut prompt).await.is_err() {
            eprintln!("Warning: swarm worker abort timed out after {reason}");
        }
        return Err(reason.into());
    }
    if let Some(limit) = session.run_limit_stop() {
        return Err(limit.message());
    }
    session.with_state(|state| {
        let last = state.messages.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
        if let Some(assistant) = last {
            match assistant.stop_reason {
                StopReason::Aborted => return Err("Cancelled".into()),
                StopReason::Error => {
                    return Err(assistant.error_message.as_deref().unwrap_or("Worker model request failed").to_owned());
                }
                _ => {}
            }
        }
        Ok(())
    })?;
    Ok(session.last_assistant_text().unwrap_or_default())
}
