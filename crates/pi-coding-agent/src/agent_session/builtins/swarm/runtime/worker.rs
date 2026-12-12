use super::*;

impl SwarmRuntime {
    pub async fn add_workers(
        self: &Arc<Self>,
        req: AddWorkerRequest,
        cancel: &CancellationToken,
    ) -> Result<AddWorkerResult, String> {
        let _addition = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Cancelled".into()),
            guard = self.additions.lock() => guard,
        };
        if !self.accepts_calls() {
            return Err("Swarm session is closed.".into());
        }
        let coord = self.coordinator().ok_or_else(|| "Swarm session is closed.".to_string())?;
        let base_brief = req.brief.trim();
        if base_brief.is_empty() {
            return Err("`brief` is required when adding a worker.".into());
        }
        let specs = expand_worker_specs(&req.name, base_brief, req.n, &req.tasks)?;
        let model = self.resolve_model(&req.caller, req.model.as_deref())?;
        if !specs.iter().all(|(name, _)| is_monitor_name(name)) {
            self.check_model_quota(&model)?;
        }
        let model_label = format_model_id(&model);
        let parent_cwd = self.caller_cwd(&req.caller).unwrap_or_else(|| coord.cwd().to_path_buf());
        let fork_messages = match req.fork.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(source_name) => {
                let source = self
                    .session_for_member(source_name)
                    .ok_or_else(|| format!("Cannot fork from `{source_name}`: member is not loaded."))?;
                Some(source.messages())
            }
        };

        // Resolve channels: explicit list, or inherit caller's channels when caller is a worker.
        let resolved_channels: Option<Vec<String>> = {
            let board = lock(&self.board);
            for (worker_name, _) in &specs {
                if board.members.contains_key(worker_name) {
                    return Err(format!(
                        "Member `{worker_name}` already exists (killed names cannot be reused; pick a fresh name)."
                    ));
                }
            }
            match &req.channels {
                Some(list) if !list.is_empty() => {
                    for ch in list {
                        let info = board.channels.get(ch).ok_or_else(|| {
                            format!("Unknown channel `#{ch}`. Create it first with action:\"channel\".")
                        })?;
                        if info.archived {
                            return Err(format!("Channel `#{ch}` is archived."));
                        }
                    }
                    Some(list.to_vec())
                }
                _ => board.members.get(&req.caller).and_then(|m| {
                    (!m.is_coordinator()).then(|| m.channels.as_deref().map(<[String]>::to_vec)).flatten()
                }),
            }
        };
        let home_channel =
            resolved_channels.as_deref().and_then(|c| c.first()).map_or(MAIN, String::as_str).to_string();

        let worktree_root = coord.services().agent_dir.join("swarm-worktrees").join(coord.session_id());
        let mut spawned = Vec::with_capacity(specs.len());

        for (worker_name, worker_brief) in specs {
            if cancel.is_cancelled() || !self.accepts_calls() {
                return Err(format!("Swarm add cancelled after starting {} worker(s).", spawned.len()));
            }
            let workspace = if req.workspace == WorkspaceMode::Inherit {
                PreparedWorkspace::inherited(&parent_cwd)
            } else {
                let mode = req.workspace;
                let cwd = parent_cwd.to_path_buf();
                let root = worktree_root.to_path_buf();
                let name = worker_name.to_owned();
                tokio::task::spawn_blocking(move || {
                    let tag = crate::session::ids::random_hex(12);
                    PreparedWorkspace::prepare(mode, &cwd, &root, &name, &tag)
                })
                .await
                .map_err(|error| error.to_string())??
            };
            let board_text = format!("@{worker_name} {worker_brief}");
            let is_monitor = is_monitor_name(&worker_name);
            let is_narrator = is_narrator_name(&worker_name);
            let post_channel = if is_monitor || is_narrator { MAIN.to_owned() } else { home_channel.to_owned() };
            let brief_msg = {
                let mut board = lock(&self.board);
                board.post(&req.caller, board_text, Some("brief".into()), Some(post_channel.to_owned()), None)?
            };

            if is_monitor {
                let workspace_display = workspace.path.display().to_string();
                {
                    let mut board = lock(&self.board);
                    board.members.insert(
                        worker_name.to_owned(),
                        MemberEntry {
                            name: worker_name.to_owned(),
                            role: MemberRole::Worker,
                            added_by: Some(req.caller.to_owned()),
                            brief: worker_brief,
                            model: model_label.to_owned(),
                            workspace_mode: WorkspaceMode::Inherit,
                            workspace_path: workspace.path,
                            state: MemberState::Waiting,
                            wake_mode: WakeMode::Mentions,
                            wait_since: brief_msg.seq,
                            last_read_seq: brief_msg.seq,
                            last_post_seq: 0,
                            last_post_time: None,
                            channels: None,
                            session_id: None,
                            current_action: Some("Watching for stalls".into()),
                            steps: Vec::new(),
                            output: Some("Stall monitor active (local zero-token loop).".into()),
                            error: None,
                            started: Instant::now(),
                            finished_ms: None,
                            usage: None,
                        },
                    );
                    board.persist_members();
                }
                self.start_monitor_loop(worker_name.to_owned());
                spawned.push(SpawnedWorker {
                    name: worker_name,
                    seq: brief_msg.seq,
                    channel: MAIN.to_owned(),
                    model: model_label.to_owned(),
                    workspace: workspace_display,
                });
                continue;
            }

            let child = match self
                .create_worker_session(
                    &coord,
                    &worker_name,
                    &post_channel,
                    &workspace,
                    model.clone(),
                    fork_messages.as_deref().map_or(WorkerHistory::Fresh, WorkerHistory::Fork),
                )
                .await
            {
                Ok(session) => session,
                Err(err) => {
                    if let Err(cleanup) = workspace.cleanup() {
                        return Err(format!("Failed to start worker `{worker_name}`: {err:#}. {cleanup}"));
                    }
                    return Err(format!("Failed to start worker `{worker_name}`: {err:#}"));
                }
            };

            let initial_prompt = worker_initial_message(&worker_name, brief_msg.seq, &post_channel, &worker_brief);
            let workspace_display = workspace.path.display().to_string();
            let session_id = child.session_id();
            {
                let mut board = lock(&self.board);
                board.members.insert(
                    worker_name.to_owned(),
                    MemberEntry {
                        name: worker_name.to_owned(),
                        role: MemberRole::Worker,
                        added_by: Some(req.caller.to_owned()),
                        brief: worker_brief,
                        model: model_label.to_owned(),
                        workspace_mode: workspace.mode,
                        workspace_path: workspace.path.to_path_buf(),
                        state: MemberState::Working,
                        wake_mode: if is_narrator { WakeMode::Anything } else { WakeMode::Working },
                        wait_since: if is_narrator { 0 } else { brief_msg.seq },
                        last_read_seq: if is_narrator { 0 } else { brief_msg.seq },
                        last_post_seq: 0,
                        last_post_time: None,
                        channels: if is_narrator { None } else { resolved_channels.as_deref().map(<[String]>::to_vec) },
                        session_id: Some(session_id),
                        current_action: Some("Starting…".into()),
                        steps: Vec::new(),
                        output: None,
                        error: None,
                        started: Instant::now(),
                        finished_ms: None,
                        usage: None,
                    },
                );
                board.persist_members();
            }

            self.launch_worker(worker_name.to_owned(), initial_prompt, child, workspace)?;

            spawned.push(SpawnedWorker {
                name: worker_name,
                seq: brief_msg.seq,
                channel: post_channel,
                model: model_label.to_owned(),
                workspace: workspace_display,
            });
        }

        self.notify_ui();
        Ok(AddWorkerResult { spawned })
    }

    async fn create_worker_session(
        self: &Arc<Self>,
        coord: &AgentSession,
        worker_name: &str,
        home_channel: &str,
        workspace: &PreparedWorkspace,
        model: Model,
        history: WorkerHistory<'_>,
    ) -> anyhow::Result<Arc<AgentSession>> {
        let is_narrator = is_narrator_name(worker_name);
        let worker_prompt = if is_narrator {
            let (dir_hint, existing_prefs) = {
                let board = lock(&self.board);
                let hint = board
                    .persist_dir
                    .as_ref()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| "in-memory swarm overview".to_owned());
                let prefs = board.persist_dir.as_deref().and_then(load_prefs);
                (hint, prefs)
            };
            let mut prompt = narrator_system_prompt(worker_name, &dir_hint);
            if let Some(prefs) = existing_prefs {
                prompt.push_str("\n\nExisting user preferences (`prefs.md`):\n");
                prompt.push_str(&prefs);
            }
            prompt
        } else {
            worker_system_prompt(worker_name, home_channel)
        };
        let mut services = coord.services().clone();
        services.cwd = workspace.path.to_path_buf();
        let worker_settings = crate::settings::SettingsManager::in_memory(
            serde_json::to_value(coord.settings().settings()).unwrap_or_default(),
        );
        worker_settings.set_retry_enabled(false);
        services.settings = Arc::new(worker_settings);
        services.resource_loader = Arc::new(Mutex::new(coord.services().resources().for_subagent(&worker_prompt)));

        let (persist, session_dir, parent_file) = {
            let mgr = coord.session_manager();
            (mgr.is_persisted(), mgr.session_dir().to_path_buf(), mgr.file().map(|p| p.display().to_string()))
        };
        let fork = match &history {
            WorkerHistory::Fork(messages) => Some(*messages),
            _ => None,
        };
        let mut session_mgr = match history {
            WorkerHistory::Resume(manager) => *manager,
            _ if persist => SessionManager::create_with(
                &workspace.path,
                Some(&session_dir),
                NewSessionOptions { parent_session: parent_file, ..NewSessionOptions::default() },
            )?,
            _ => SessionManager::in_memory(&workspace.path),
        };
        if let Some(messages) = fork {
            for msg in messages {
                session_mgr.append_message(msg)?;
            }
        }

        let (tools, swarm_tools): (Vec<String>, Vec<SharedTool>) = if is_narrator {
            (
                ["read_board", "swarm_wait", "update_overview", "swarm"].map(str::to_owned).to_vec(),
                vec![
                    Arc::new(SwarmTool::for_member(Arc::clone(self), worker_name)),
                    Arc::new(ReadBoardTool::new(Arc::clone(self), worker_name)),
                    Arc::new(SwarmWaitTool::new(Arc::clone(self), worker_name)),
                    Arc::new(UpdateOverviewTool::new(Arc::clone(self), worker_name)),
                ],
            )
        } else {
            let parent_active = coord.active_tool_names();
            let mut list: Vec<String> = ALL_TOOLS
                .iter()
                .copied()
                .filter(|name| parent_active.iter().any(|active| active == name))
                .map(str::to_owned)
                .collect();
            list.extend(["swarm", "post_message", "read_board", "swarm_wait"].map(str::to_owned));
            let custom: Vec<SharedTool> = vec![
                Arc::new(SwarmTool::for_member(Arc::clone(self), worker_name)),
                Arc::new(PostMessageTool::new(Arc::clone(self), worker_name)),
                Arc::new(ReadBoardTool::new(Arc::clone(self), worker_name)),
                Arc::new(SwarmWaitTool::new(Arc::clone(self), worker_name)),
            ];
            (list, custom)
        };

        let mut options = CreateAgentSessionOptions::new(services, session_mgr);
        options.model = Some(model);
        options.thinking_level = Some(coord.thinking_level());
        options.fast = Some(coord.fast_mode());
        options.tools = Some(tools);
        options.custom_tools = swarm_tools;
        options.tool_options = lock(&coord.tools).tool_options.clone();
        options.run_limits = coord.run_limits();
        options.exclude_tools = vec!["todo".to_string()];

        let child = create_agent_session(options).await?.session;
        *lock(&child.sdk_before_tool_call) = Some(before_tool_call_hook(Weak::clone(&coord.weak)));
        Ok(child)
    }

    fn launch_worker(
        self: &Arc<Self>,
        name: String,
        prompt: String,
        child: Arc<AgentSession>,
        workspace: PreparedWorkspace,
    ) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let wake = Arc::new(Notify::new());
        let wake_override = Arc::new(Mutex::new(None));
        {
            let mut workers = lock(&self.workers);
            if !self.accepts_calls() {
                return Err("The swarm stopped while the worker was being prepared.".into());
            }
            let mut board = lock(&self.board);
            let entry = board.members.get_mut(&name).ok_or("Worker no longer exists.")?;
            if entry.state == MemberState::Killed {
                return Err(format!("Worker `{name}` was killed during startup."));
            }
            entry.state = MemberState::Working;
            workers.insert(
                name.to_owned(),
                WorkerHandle {
                    session: Arc::clone(&child),
                    cancel: cancel.child_token(),
                    wake: Arc::clone(&wake),
                    wake_override: Arc::clone(&wake_override),
                    workspace,
                },
            );
        }
        self.spawn_worker_task(name, prompt, child, cancel, wake, wake_override);
        Ok(())
    }

    pub(super) async fn resume_addressed_workers(self: &Arc<Self>, coordinator: &AgentSession) {
        let candidates = {
            let board = lock(&self.board);
            board
                .members
                .values()
                .filter(|entry| entry.state == MemberState::Stopped)
                .filter_map(|entry| {
                    let seq = board
                        .pending_wake_messages(&entry.name, entry.wait_since.max(entry.last_read_seq), entry.wake_mode)
                        .last()?
                        .seq;
                    Some((entry.name.to_owned(), seq))
                })
                .collect::<Vec<_>>()
        };
        for (name, seq) in candidates {
            if let Err(error) = self.resume_worker(coordinator, &name, seq).await
                && let Some(entry) = lock(&self.board).members.get_mut(&name)
            {
                entry.error = Some(error);
            }
        }
    }

    async fn resume_worker(self: &Arc<Self>, coordinator: &AgentSession, name: &str, seq: u64) -> Result<(), String> {
        if is_monitor_name(name) {
            {
                let mut board = lock(&self.board);
                let Some(entry) = board.members.get_mut(name) else { return Ok(()) };
                if entry.state != MemberState::Stopped {
                    return Ok(());
                }
                entry.state = MemberState::Waiting;
                entry.wake_mode = WakeMode::Mentions;
                entry.wait_since = seq;
                entry.current_action = Some("Watching for stalls".into());
                board.persist_members();
            }
            self.start_monitor_loop(name.to_owned());
            self.notify_ui();
            return Ok(());
        }
        let (id, path, model_id, channel, cursor) = {
            let mut board = lock(&self.board);
            let entry = board.members.get_mut(name).ok_or("Unknown worker.")?;
            if entry.state != MemberState::Stopped || entry.wait_since >= seq {
                return Ok(());
            }
            let cursor = entry.wait_since.max(entry.last_read_seq);
            entry.wait_since = seq;
            (
                entry.session_id.as_deref().map(str::to_owned),
                entry.workspace_path.to_path_buf(),
                entry.model.to_owned(),
                entry.home_channel().to_owned(),
                cursor,
            )
        };
        let (dir, parent_file) = {
            let manager = coordinator.session_manager();
            (manager.session_dir().to_path_buf(), manager.file().map(Path::to_path_buf))
        };
        let id = id.ok_or("The stopped worker has no saved conversation.")?;
        let parent_file = parent_file.ok_or("The coordinator has no saved conversation.")?;
        let model = self.resolve_model("coordinator", Some(&model_id))?;
        let expected_cwd = path.display().to_string();
        let worker_session = tokio::task::spawn_blocking(move || {
            let saved = crate::session::list_sessions(&dir)
                .into_iter()
                .find(|item| {
                    item.id == id
                        && item.cwd == expected_cwd
                        && item.parent_session_path.as_deref().map(Path::new) == Some(&parent_file)
                })
                .ok_or_else(|| anyhow::anyhow!("Worker conversation is missing or does not belong to this swarm."))?;
            SessionManager::open_with(&saved.path, Some(&dir), None)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
        let workspace = PreparedWorkspace::inherited(&path);
        let child = self
            .create_worker_session(
                coordinator,
                name,
                &channel,
                &workspace,
                model,
                WorkerHistory::Resume(Box::new(worker_session)),
            )
            .await
            .map_err(|error| error.to_string())?;
        self.launch_worker(
            name.into(),
            format!("Swarm board has a message at #{seq}. Read the board using since {cursor}."),
            child,
            workspace,
        )
    }
}

fn expand_worker_specs(
    base_name: &str,
    brief: &str,
    n: Option<usize>,
    tasks: &[String],
) -> Result<Vec<(String, String)>, String> {
    let base = base_name.trim();
    validate_worker_name(base)?;
    if !tasks.is_empty() && n.is_some() {
        return Err("Provide either `tasks` or `n`, not both.".into());
    }
    if !tasks.is_empty() {
        if tasks.len() > MAX_BATCH_ADD {
            return Err(format!("At most {MAX_BATCH_ADD} workers can be added in one call."));
        }
        let mut out = Vec::with_capacity(tasks.len());
        for (idx, slice) in tasks.iter().enumerate() {
            let name = format!("{base}-{}", idx + 1);
            validate_worker_name(&name)?;
            let slice_text = slice.trim();
            if slice_text.is_empty() {
                return Err(format!("Task entry {} is empty.", idx + 1));
            }
            out.push((name, format!("{brief}\n\nYour slice:\n{slice_text}")));
        }
        return Ok(out);
    }
    if let Some(count) = n {
        if count == 0 || count > MAX_BATCH_ADD {
            return Err(format!("`n` must be between 1 and {MAX_BATCH_ADD}."));
        }
        if count == 1 {
            return Ok(vec![(base.to_string(), brief.to_string())]);
        }
        let mut out = Vec::with_capacity(count);
        for idx in 1..=count {
            let name = format!("{base}-{idx}");
            validate_worker_name(&name)?;
            out.push((name, brief.to_string()));
        }
        return Ok(out);
    }
    Ok(vec![(base.to_string(), brief.to_string())])
}
