use super::*;

impl BoardState {
    pub fn persist_members(&self) {
        if let Err(error) = self.write_roster() {
            eprintln!("Warning: could not write Swarm roster: {error:#}");
        }
    }

    fn write_roster(&self) -> anyhow::Result<()> {
        let Some(dir) = &self.persist_dir else { return Ok(()) };
        std::fs::create_dir_all(dir)?;
        let members: BTreeMap<_, _> = self
            .members
            .iter()
            .map(|(name, m)| {
                (
                    name,
                    json!({
                        "role": m.role, "added_by": m.added_by, "brief": m.brief, "model": m.model,
                        "workspace_mode": m.workspace_mode, "workspace": m.workspace_path, "state": m.state,
                        "wake_mode": m.wake_mode, "wait_since": m.wait_since, "last_read_seq": m.last_read_seq,
                        "last_post_seq": m.last_post_seq, "last_post_time": m.last_post_time,
                        "channels": m.channels, "session_id": m.session_id
                    }),
                )
            })
            .collect();
        let payload = json!({"active": self.active, "title": self.title, "members": members,
            "channels": self.channels.values().collect::<Vec<_>>()});
        let target = dir.join("members.json");
        let temporary = dir.join(format!(".members-{}.tmp", std::process::id()));
        let data = serde_json::to_vec_pretty(&payload)?;
        std::fs::write(&temporary, data)?;
        std::fs::rename(&temporary, &target)?;
        Ok(())
    }

    pub(super) fn persist_append(&self, msg: &BoardMessage) -> anyhow::Result<()> {
        let Some(dir) = &self.persist_dir else { return Ok(()) };
        std::fs::create_dir_all(dir)?;
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        OpenOptions::new().create(true).append(true).open(dir.join("board.jsonl"))?.write_all(&line)?;
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct PersistedRoster {
    pub(super) active: bool,
    pub(super) title: Option<String>,
    pub(super) members: BTreeMap<String, PersistedMember>,
    pub(super) channels: Vec<ChannelInfo>,
}

#[derive(Deserialize)]
pub(super) struct PersistedMember {
    pub(super) role: MemberRole,
    added_by: Option<String>,
    #[serde(default)]
    brief: String,
    model: String,
    workspace_mode: WorkspaceMode,
    workspace: PathBuf,
    state: MemberState,
    wake_mode: WakeMode,
    wait_since: u64,
    last_read_seq: u64,
    last_post_seq: u64,
    last_post_time: Option<String>,
    channels: Option<Vec<String>>,
    session_id: Option<String>,
}

impl PersistedMember {
    pub(super) fn into_entry(self, name: String) -> MemberEntry {
        let state = match (self.role, self.state) {
            (MemberRole::Coordinator, _) => MemberState::Waiting,
            (_, MemberState::Killed) => MemberState::Killed,
            _ => MemberState::Stopped,
        };
        MemberEntry {
            name,
            role: self.role,
            added_by: self.added_by,
            brief: self.brief,
            model: self.model,
            workspace_mode: self.workspace_mode,
            workspace_path: self.workspace,
            state,
            wake_mode: self.wake_mode,
            wait_since: self.wait_since,
            last_read_seq: self.last_read_seq,
            last_post_seq: self.last_post_seq,
            last_post_time: self.last_post_time,
            channels: self.channels,
            session_id: self.session_id,
            current_action: None,
            steps: Vec::new(),
            output: None,
            error: None,
            started: Instant::now(),
            finished_ms: Some(0),
            usage: None,
        }
    }
}

pub(super) fn open_optional(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn read_log(path: &Path) -> anyhow::Result<Vec<BoardMessage>> {
    let Some(file) = open_optional(path)? else { return Ok(Vec::new()) };
    let mut messages = Vec::new();
    for line in BufReader::new(file).lines() {
        let message: BoardMessage = serde_json::from_str(&line?)?;
        anyhow::ensure!(message.seq == messages.len() as u64 + 1, "Non-contiguous Swarm board log");
        messages.push(message);
    }
    Ok(messages)
}
