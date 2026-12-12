use super::*;

impl SwarmRuntime {
    pub fn update_overview(&self, view: SwarmOverview, preference: Option<&str>) -> Result<u64, String> {
        let seq = view.as_of_seq;
        {
            let mut board = lock(&self.board);
            board.set_overview(view)?;
            if let Some(pref) = preference.map(str::trim).filter(|s| !s.is_empty())
                && let Some(dir) = &board.persist_dir
            {
                append_pref(dir, pref)?;
            }
        }
        self.notify_ui();
        Ok(seq)
    }

    pub fn submit_feedback(&self, feedback: &str) -> Result<String, String> {
        let trimmed = feedback.trim();
        if trimmed.is_empty() {
            return Err("Feedback cannot be empty. Usage: `/swarm feedback <preference>`.".into());
        }
        let msg = {
            let mut board = lock(&self.board);
            if let Some(dir) = &board.persist_dir {
                append_pref(dir, trimmed)?;
            }
            board.post(
                "coordinator",
                format!("@narrator user feedback: {trimmed}"),
                Some("feedback".into()),
                Some(MAIN.into()),
                None,
            )?
        };
        self.notify_ui();
        Ok(format!("Recorded Swarm feedback at #{}.", msg.seq))
    }

    pub(super) fn check_model_quota(&self, model: &Model) -> Result<(), String> {
        lock(&self.quota).check_usable(&format_model_id(model), SystemTime::now())
    }

    pub(super) fn record_worker_quota_hit(&self, worker_name: &str, model_id: &str, error: &str) {
        let Some(hit) = classify_quota_error(error) else { return };
        let note = hit.note.clone();
        let resets = lock(&self.quota).record_hit(model_id, hit, SystemTime::now());
        let notice = format!(
            "@coordinator [quota] @{worker_name} hit quota/capacity limit on {model_id} (resets in {resets}): {note}. Switch with swarm{{action:\"model\", name:\"{worker_name}\", model:\"<other>\"}} or re-mention after reset."
        );
        if let Err(post_err) =
            lock(&self.board).post(worker_name, notice, Some("quota".into()), Some(MAIN.into()), None)
        {
            eprintln!("Warning: could not post Swarm quota notice: {post_err}");
        }
        self.notify_ui();
    }

    pub(super) fn start_monitor_loop(self: &Arc<Self>, monitor_name: String) {
        if let Some(prev) = lock(&self.monitor_cancel).take() {
            prev.cancel();
        }
        let cancel = CancellationToken::new();
        *lock(&self.monitor_cancel) = Some(cancel.clone());
        let rt = Arc::downgrade(self);
        let mut changes = self.board_changed.subscribe();
        let interval = monitor_tick_interval();
        tokio::spawn(async move {
            let mut engine = MonitorEngine::default();
            let mut last_seen_head = 0u64;
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let Some(rt) = rt.upgrade() else { break };
                        if rt.disposed.load(Ordering::Acquire) || !rt.accepts_calls() {
                            break;
                        }
                        let mut board = lock(&rt.board);
                        let alive = board.members.get(&monitor_name).is_some_and(|m| m.state.is_live());
                        if !alive {
                            break;
                        }
                        let head = board.head();
                        if head > last_seen_head {
                            let resumed = board.messages[last_seen_head as usize..]
                                .iter()
                                .any(|msg| !msg.is_control() && msg.agent != monitor_name && (engine.dormant || mentions(&msg.text, &monitor_name)));
                            last_seen_head = head;
                            if resumed && engine.dormant {
                                engine.wake();
                                if let Some(entry) = board.members.get_mut(&monitor_name) {
                                    entry.wake_mode = WakeMode::Mentions;
                                    entry.current_action = Some("Watching for stalls".into());
                                }
                            }
                        }
                    }
                    () = tokio::time::sleep(interval), if !engine.dormant => {
                        let Some(rt) = rt.upgrade() else { break };
                        if rt.disposed.load(Ordering::Acquire) || !rt.accepts_calls() {
                            break;
                        }
                        let decision = {
                            let board = lock(&rt.board);
                            let alive = board.members.get(&monitor_name).is_some_and(|m| m.state.is_live());
                            if !alive {
                                break;
                            }
                            engine.evaluate(&board, &monitor_name)
                        };
                        match decision {
                            MonitorDecision::NoOp => {}
                            MonitorDecision::GoDormant(reason) => {
                                let mut board = lock(&rt.board);
                                let head = board.head();
                                if let Some(entry) = board.members.get_mut(&monitor_name) {
                                    entry.wake_mode = WakeMode::Anything;
                                    entry.current_action = Some(format!("Dormant ({reason})"));
                                    entry.last_read_seq = head;
                                }
                                board.persist_members();
                                drop(board);
                                rt.notify_ui();
                            }
                            MonitorDecision::Post { target, text } => {
                                let mut board = lock(&rt.board);
                                if let Err(err) = board.post(&monitor_name, text, Some("stall".into()), Some(MAIN.into()), None) {
                                    eprintln!("Warning: monitor could not post stall notice: {err}");
                                }
                                let head = board.head();
                                last_seen_head = head;
                                if let Some(entry) = board.members.get_mut(&monitor_name) {
                                    entry.last_read_seq = head;
                                    entry.wait_since = head;
                                    entry.current_action = Some(format!("Alerted @{target}"));
                                }
                                board.persist_members();
                                drop(board);
                                rt.notify_ui();
                            }
                        }
                    }
                }
            }
        });
    }
}
